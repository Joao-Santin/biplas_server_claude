//! Dados do eGestor gravados pela sincronização, para os programas da rede.
//! Cada rota devolve uma lista com o JSON de cada registro exatamente como o
//! eGestor o devolveu. A data dos dados é `ultima_ok_em` em `GET /api/sync`.

use axum::{
    Router,
    extract::{Path, Query, State},
    http::header::CONTENT_TYPE,
    response::IntoResponse,
    routing::get,
};
use serde::Deserialize;

use crate::{error::AppError, state::AppState};

pub fn router() -> Router<AppState> {
    Router::new().route("/dados/egestor/{recurso}", get(listar))
}

#[derive(Deserialize)]
struct Filtro {
    /// Só para `producao`: `true` = só as OPs em aberto.
    #[serde(default)]
    abertas: bool,
    /// Só para `vendas_concluidas`: data da venda (`dtVenda`) a partir de (AAAA-MM-DD).
    de: Option<String>,
    /// Só para `vendas_concluidas`: data da venda até (AAAA-MM-DD, inclusive).
    ate: Option<String>,
}

/// "2026-11-30" → ok; qualquer outra coisa é recusada.
fn data_valida(s: &str) -> bool {
    chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
}

/// GET /api/dados/egestor/{produtos|categorias|composicoes|producao|vendas|vendas_concluidas}
/// [?abertas=true] [?de=AAAA-MM-DD&ate=AAAA-MM-DD]
async fn listar(
    State(state): State<AppState>,
    Path(recurso): Path<String>,
    Query(f): Query<Filtro>,
) -> Result<impl IntoResponse, AppError> {
    let sql = match recurso.as_str() {
        "produtos" => "SELECT COALESCE(jsonb_agg(dados ORDER BY codigo), '[]')::text FROM egestor_produtos",
        "categorias" => "SELECT COALESCE(jsonb_agg(dados ORDER BY codigo), '[]')::text FROM egestor_categorias",
        // Pedidos de venda em orçamento, com os itens.
        "vendas" => "SELECT COALESCE(jsonb_agg(dados ORDER BY codigo), '[]')::text FROM egestor_vendas",
        // Pedidos de venda concluídos (situação 50), com os itens, filtrados pela data da venda.
        "vendas_concluidas" => {
            for d in [&f.de, &f.ate].into_iter().flatten() {
                if !data_valida(d) {
                    return Err(AppError::BadRequest(format!("Data \"{d}\" inválida: use AAAA-MM-DD.")));
                }
            }
            let corpo: String = sqlx::query_scalar(
                "SELECT COALESCE(jsonb_agg(dados ORDER BY codigo), '[]')::text FROM egestor_vendas_concluidas
                 WHERE ($1::text IS NULL OR dados ->> 'dtVenda' >= $1)
                   AND ($2::text IS NULL OR dados ->> 'dtVenda' <= $2)",
            )
            .bind(&f.de)
            .bind(&f.ate)
            .fetch_one(state.db()?)
            .await?;
            return Ok(([(CONTENT_TYPE, "application/json")], corpo));
        }
        "composicoes" => {
            "SELECT COALESCE(jsonb_agg(dados ORDER BY cod_produto), '[]')::text FROM egestor_composicoes"
        }
        "producao" if f.abertas => {
            "SELECT COALESCE(jsonb_agg(dados ORDER BY codigo), '[]')::text FROM egestor_producao WHERE aberta"
        }
        "producao" => "SELECT COALESCE(jsonb_agg(dados ORDER BY codigo), '[]')::text FROM egestor_producao",
        _ => {
            return Err(AppError::NotFound(format!(
                "Recurso \"{recurso}\" não existe. Use produtos, categorias, composicoes, producao, vendas ou vendas_concluidas."
            )));
        }
    };
    // O JSON é montado pelo próprio PostgreSQL e vai direto na resposta.
    let corpo: String = sqlx::query_scalar(sql).fetch_one(state.db()?).await?;
    Ok(([(CONTENT_TYPE, "application/json")], corpo))
}
