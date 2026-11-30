//! Perfis de visualização do Panorama de Injetados: filtros e colunas das abas
//! Necessidades e Produtos salvos com um nome.
//!
//! Cada perfil é da conta da sessão (`Authorization: Bearer`): só quem criou
//! lista, aplica, atualiza ou exclui. O conteúdo (`config`) é do programa; o
//! servidor só confere que é um objeto JSON.
//!
//! Mudanças são avisadas em `/api/notificacoes` (recurso `perfis`), para a
//! mesma conta aberta em outro computador reler a lista.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, put},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    error::AppError,
    routes::{
        contas::conta_da_sessao,
        historico::{Autor, registrar},
    },
    sincronizacao::origem,
    state::AppState,
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/panorama/perfis/{tabela}", get(listar).post(criar))
        .route("/panorama/perfis/{tabela}/{id}", put(atualizar).delete(excluir))
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct Perfil {
    id: i64,
    nome: String,
    config: Value,
    criado_em: DateTime<Utc>,
    atualizado_em: DateTime<Utc>,
}

#[derive(Deserialize)]
struct NovoPerfil {
    nome: String,
    config: Value,
}

#[derive(Deserialize)]
struct Atualizacao {
    config: Value,
}

fn tabela_valida(tabela: &str) -> Result<(), AppError> {
    match tabela {
        "necessidades" | "produtos" => Ok(()),
        _ => Err(AppError::NotFound(format!("Tabela \"{tabela}\" não existe. Use necessidades ou produtos."))),
    }
}

fn nome_valido(nome: &str) -> Result<String, AppError> {
    let nome = nome.trim().to_string();
    let n = nome.chars().count();
    if !(1..=60).contains(&n) {
        return Err(AppError::BadRequest("O nome do perfil deve ter de 1 a 60 caracteres.".into()));
    }
    if nome.chars().any(char::is_control) {
        return Err(AppError::BadRequest("O nome do perfil tem caracteres inválidos.".into()));
    }
    Ok(nome)
}

fn config_valida(config: &Value) -> Result<(), AppError> {
    if !config.is_object() {
        return Err(AppError::BadRequest("Envie a configuração do perfil como um objeto JSON.".into()));
    }
    Ok(())
}

/// O índice único de nome por conta e tabela recusou a gravação.
fn nome_repetido(e: &sqlx::Error) -> bool {
    e.as_database_error().and_then(|d| d.constraint()) == Some("panorama_perfis_nome_idx")
}

/// GET /api/panorama/perfis/{tabela} — os perfis da conta, por nome.
async fn listar(
    State(state): State<AppState>,
    Path(tabela): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Vec<Perfil>>, AppError> {
    tabela_valida(&tabela)?;
    let conta = conta_da_sessao(&state, &headers).await?;
    let lista = sqlx::query_as(
        "SELECT id, nome, config, criado_em, atualizado_em FROM panorama_perfis
         WHERE usuario_id = $1 AND tabela = $2 ORDER BY lower(nome)",
    )
    .bind(conta.id)
    .bind(&tabela)
    .fetch_all(state.db()?)
    .await?;
    Ok(Json(lista))
}

/// POST /api/panorama/perfis/{tabela} — `{"nome", "config"}` → o perfil criado.
/// Nome repetido (sem diferenciar maiúsculas) responde 400.
async fn criar(
    State(state): State<AppState>,
    Path(tabela): Path<String>,
    headers: HeaderMap,
    autor: Autor,
    Json(p): Json<NovoPerfil>,
) -> Result<(StatusCode, Json<Perfil>), AppError> {
    tabela_valida(&tabela)?;
    let nome = nome_valido(&p.nome)?;
    config_valida(&p.config)?;
    let conta = conta_da_sessao(&state, &headers).await?;
    let perfil: Perfil = sqlx::query_as(
        "INSERT INTO panorama_perfis (usuario_id, tabela, nome, config) VALUES ($1, $2, $3, $4)
         RETURNING id, nome, config, criado_em, atualizado_em",
    )
    .bind(conta.id)
    .bind(&tabela)
    .bind(&nome)
    .bind(&p.config)
    .fetch_one(state.db()?)
    .await
    .map_err(|e| {
        if nome_repetido(&e) {
            AppError::BadRequest(format!("Você já tem um perfil chamado \"{nome}\". Use outro nome ou atualize o existente."))
        } else {
            e.into()
        }
    })?;
    state.hub.dados_mudaram("perfis", origem(&headers));
    registrar(&state, &autor, "perfil_criado", json!({ "tabela": tabela, "nome": perfil.nome })).await;
    Ok((StatusCode::CREATED, Json(perfil)))
}

/// PUT /api/panorama/perfis/{tabela}/{id} — `{"config"}`: troca o que o perfil
/// guarda pelos filtros e colunas de agora.
async fn atualizar(
    State(state): State<AppState>,
    Path((tabela, id)): Path<(String, i64)>,
    headers: HeaderMap,
    autor: Autor,
    Json(a): Json<Atualizacao>,
) -> Result<Json<Perfil>, AppError> {
    tabela_valida(&tabela)?;
    config_valida(&a.config)?;
    let conta = conta_da_sessao(&state, &headers).await?;
    let perfil: Option<Perfil> = sqlx::query_as(
        "UPDATE panorama_perfis SET config = $4, atualizado_em = now()
         WHERE id = $1 AND usuario_id = $2 AND tabela = $3
         RETURNING id, nome, config, criado_em, atualizado_em",
    )
    .bind(id)
    .bind(conta.id)
    .bind(&tabela)
    .bind(&a.config)
    .fetch_optional(state.db()?)
    .await?;
    let perfil = perfil.ok_or_else(|| AppError::NotFound("Esse perfil não existe mais.".into()))?;
    state.hub.dados_mudaram("perfis", origem(&headers));
    registrar(&state, &autor, "perfil_atualizado", json!({ "tabela": tabela, "nome": perfil.nome })).await;
    Ok(Json(perfil))
}

/// DELETE /api/panorama/perfis/{tabela}/{id}
async fn excluir(
    State(state): State<AppState>,
    Path((tabela, id)): Path<(String, i64)>,
    headers: HeaderMap,
    autor: Autor,
) -> Result<StatusCode, AppError> {
    tabela_valida(&tabela)?;
    let conta = conta_da_sessao(&state, &headers).await?;
    let nome: Option<String> = sqlx::query_scalar(
        "DELETE FROM panorama_perfis WHERE id = $1 AND usuario_id = $2 AND tabela = $3 RETURNING nome",
    )
    .bind(id)
    .bind(conta.id)
    .bind(&tabela)
    .fetch_optional(state.db()?)
    .await?;
    let nome = nome.ok_or_else(|| AppError::NotFound("Esse perfil não existe mais.".into()))?;
    state.hub.dados_mudaram("perfis", origem(&headers));
    registrar(&state, &autor, "perfil_excluido", json!({ "tabela": tabela, "nome": nome })).await;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valida_o_nome() {
        assert_eq!(nome_valido("  Compras ").unwrap(), "Compras");
        assert!(nome_valido("   ").is_err());
        assert!(nome_valido(&"x".repeat(61)).is_err());
        assert!(nome_valido("a\nb").is_err());
    }

    #[test]
    fn config_precisa_ser_objeto() {
        assert!(config_valida(&json!({ "colunas": [] })).is_ok());
        assert!(config_valida(&json!([1, 2])).is_err());
        assert!(config_valida(&Value::Null).is_err());
    }
}
