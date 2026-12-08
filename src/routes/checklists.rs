//! Checklists de inspeção do Panorama de Injetados (tela Qualidade): modelos
//! com nome, descrição, níveis de criticidade em que são chamados e itens. Cada
//! item tem uma descrição e as opções de resposta (ex.: Sim, Não, Não aplica).
//!
//! - `GET    /api/panorama/checklists`       — todas, por nome
//! - `GET    /api/panorama/checklists/{id}`
//! - `POST   /api/panorama/checklists`       — cria
//! - `PUT    /api/panorama/checklists/{id}`  — troca tudo
//! - `DELETE /api/panorama/checklists/{id}`
//!
//! Ler é livre (o terminal de operação lê sem conta). Gravar exige uma conta do
//! Panorama com a tela "qualidade". Cada item tem um `id` que não muda quando
//! a checklist é editada, para as respostas apontarem para ele. Mudanças são
//! avisadas em `/api/notificacoes` (recurso `checklists`). Cada gravação que
//! muda algo cria uma versão nova (ver `versoes`); checklist em uso em Dados
//! P/ OP não pode ser excluída.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::get,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    error::AppError,
    routes::{
        contas::exigir_tela,
        historico::{Autor, registrar},
        versoes,
    },
    sincronizacao::origem,
    state::AppState,
};

const TELA: &str = "qualidade";
const MAX_NOME: usize = 80;
const MAX_DESCRICAO: usize = 2000;
const MAX_ITENS: usize = 200;
const MAX_DESCRICAO_ITEM: usize = 300;
const MAX_OPCOES: usize = 10;
const MAX_OPCAO: usize = 40;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/panorama/checklists", get(listar).post(criar))
        .route("/panorama/checklists/{id}", get(ler).put(atualizar).delete(excluir))
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct Checklist {
    id: i64,
    nome: String,
    descricao: String,
    criticidades: Vec<i16>,
    itens: Value,
    criado_em: DateTime<Utc>,
    atualizado_em: DateTime<Utc>,
    atualizado_por: Option<String>,
    /// 1, 2, 3... (ver `versoes`).
    versao: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Item {
    id: i64,
    descricao: String,
    opcoes: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Campos {
    nome: String,
    #[serde(default)]
    descricao: String,
    #[serde(default)]
    criticidades: Vec<i16>,
    itens: Vec<Item>,
}

macro_rules! campos {
    () => {
        "id, nome, descricao, criticidades, itens, criado_em, atualizado_em, atualizado_por, versao"
    };
}

fn texto(s: &str, o_que: &str, max: usize, obrigatorio: bool) -> Result<String, AppError> {
    let s = s.trim().to_string();
    let n = s.chars().count();
    if obrigatorio && n == 0 {
        return Err(AppError::BadRequest(format!("Preencha {o_que}.")));
    }
    if n > max {
        return Err(AppError::BadRequest(format!("{o_que} pode ter até {max} caracteres.")));
    }
    Ok(s)
}

/// Confere e arruma os campos (espaços, repetições, ordem das criticidades).
fn validar(c: &mut Campos) -> Result<(), AppError> {
    c.nome = texto(&c.nome, "o nome da checklist", MAX_NOME, true)?;
    if c.nome.chars().any(char::is_control) {
        return Err(AppError::BadRequest("O nome da checklist tem caracteres inválidos.".into()));
    }
    c.descricao = texto(&c.descricao, "a descrição da checklist", MAX_DESCRICAO, false)?;
    c.criticidades.sort_unstable();
    c.criticidades.dedup();
    if c.criticidades.iter().any(|n| !(1..=6).contains(n)) {
        return Err(AppError::BadRequest("Os níveis de criticidade vão de 1 a 6.".into()));
    }
    if c.itens.is_empty() {
        return Err(AppError::BadRequest("Adicione pelo menos um item.".into()));
    }
    if c.itens.len() > MAX_ITENS {
        return Err(AppError::BadRequest(format!("Uma checklist pode ter até {MAX_ITENS} itens.")));
    }
    let mut ids = Vec::with_capacity(c.itens.len());
    for (i, item) in c.itens.iter_mut().enumerate() {
        let n = i + 1;
        if item.id <= 0 || ids.contains(&item.id) {
            return Err(AppError::BadRequest(format!("O item {n} tem um id inválido ou repetido.")));
        }
        ids.push(item.id);
        item.descricao = texto(&item.descricao, &format!("a descrição do item {n}"), MAX_DESCRICAO_ITEM, true)?;
        let mut opcoes: Vec<String> = Vec::new();
        for o in &item.opcoes {
            let o = texto(o, &format!("uma opção do item {n}"), MAX_OPCAO, false)?;
            if !o.is_empty() && !opcoes.iter().any(|x| x.to_lowercase() == o.to_lowercase()) {
                opcoes.push(o);
            }
        }
        if opcoes.is_empty() {
            return Err(AppError::BadRequest(format!("O item {n} precisa de pelo menos uma opção de resposta.")));
        }
        if opcoes.len() > MAX_OPCOES {
            return Err(AppError::BadRequest(format!("O item {n} pode ter até {MAX_OPCOES} opções.")));
        }
        item.opcoes = opcoes;
    }
    Ok(())
}

/// O índice único de nome recusou a gravação.
fn nome_repetido(e: sqlx::Error, nome: &str) -> AppError {
    if e.as_database_error().and_then(|d| d.constraint()) == Some("panorama_checklists_nome_idx") {
        AppError::BadRequest(format!("Já existe uma checklist chamada \"{nome}\". Use outro nome."))
    } else {
        e.into()
    }
}

fn detalhe(c: &Checklist) -> Value {
    let n = c.itens.as_array().map_or(0, Vec::len);
    json!({ "id": c.id, "nome": c.nome, "itens": n, "criticidades": c.criticidades, "versao": c.versao })
}

fn nao_existe() -> AppError {
    AppError::NotFound("Essa checklist não existe mais.".into())
}

/// GET /api/panorama/checklists — todas, por nome.
async fn listar(State(state): State<AppState>) -> Result<Json<Vec<Checklist>>, AppError> {
    let sql = concat!("SELECT ", campos!(), " FROM panorama_checklists ORDER BY lower(nome)");
    Ok(Json(sqlx::query_as(sql).fetch_all(state.db()?).await?))
}

/// GET /api/panorama/checklists/{id}
async fn ler(State(state): State<AppState>, Path(id): Path<i64>) -> Result<Json<Checklist>, AppError> {
    let sql = concat!("SELECT ", campos!(), " FROM panorama_checklists WHERE id = $1");
    let c: Option<Checklist> = sqlx::query_as(sql).bind(id).fetch_optional(state.db()?).await?;
    c.map(Json).ok_or_else(nao_existe)
}

/// POST /api/panorama/checklists — `{"nome", "descricao", "criticidades", "itens"}`.
async fn criar(
    State(state): State<AppState>,
    headers: HeaderMap,
    autor: Autor,
    Json(mut c): Json<Campos>,
) -> Result<(StatusCode, Json<Checklist>), AppError> {
    validar(&mut c)?;
    exigir_tela(&state, &headers, TELA).await?;
    let itens = serde_json::to_value(&c.itens).map_err(|e| AppError::Internal(e.to_string()))?;
    let sql = concat!(
        "INSERT INTO panorama_checklists (nome, descricao, criticidades, itens, atualizado_por)
         VALUES ($1, $2, $3, $4, $5) RETURNING ",
        campos!()
    );
    let mut tx = state.db()?.begin().await?;
    let ck: Checklist = sqlx::query_as(sql)
        .bind(&c.nome)
        .bind(&c.descricao)
        .bind(&c.criticidades)
        .bind(&itens)
        .bind(&autor.usuario)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| nome_repetido(e, &c.nome))?;
    versoes::gravar(&mut tx, versoes::CHECKLIST, ck.id, ck.versao, &ck, autor.usuario.as_deref()).await?;
    tx.commit().await?;
    state.hub.dados_mudaram("checklists", origem(&headers));
    registrar(&state, &autor, "checklist_criada", detalhe(&ck)).await;
    Ok((StatusCode::CREATED, Json(ck)))
}

/// PUT /api/panorama/checklists/{id} — mesmos campos do POST; troca tudo. Se algo
/// mudou, soma 1 à versão; se não, devolve a checklist como está.
async fn atualizar(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    autor: Autor,
    Json(mut c): Json<Campos>,
) -> Result<Json<Checklist>, AppError> {
    validar(&mut c)?;
    exigir_tela(&state, &headers, TELA).await?;
    let itens = serde_json::to_value(&c.itens).map_err(|e| AppError::Internal(e.to_string()))?;
    let mut tx = state.db()?.begin().await?;
    // Trava a checklist: duas gravações ao mesmo tempo não pegam a mesma versão.
    let sql = concat!("SELECT ", campos!(), " FROM panorama_checklists WHERE id = $1 FOR UPDATE");
    let atual: Option<Checklist> = sqlx::query_as(sql).bind(id).fetch_optional(&mut *tx).await?;
    let atual = atual.ok_or_else(nao_existe)?;
    if atual.nome == c.nome && atual.descricao == c.descricao && atual.criticidades == c.criticidades && atual.itens == itens {
        return Ok(Json(atual));
    }
    let sql = concat!(
        "UPDATE panorama_checklists SET nome = $2, descricao = $3, criticidades = $4, itens = $5,
             atualizado_por = $6, atualizado_em = now(), versao = versao + 1
         WHERE id = $1 RETURNING ",
        campos!()
    );
    let ck: Checklist = sqlx::query_as(sql)
        .bind(id)
        .bind(&c.nome)
        .bind(&c.descricao)
        .bind(&c.criticidades)
        .bind(&itens)
        .bind(&autor.usuario)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| nome_repetido(e, &c.nome))?;
    versoes::gravar(&mut tx, versoes::CHECKLIST, ck.id, ck.versao, &ck, autor.usuario.as_deref()).await?;
    tx.commit().await?;
    state.hub.dados_mudaram("checklists", origem(&headers));
    registrar(&state, &autor, "checklist_alterada", detalhe(&ck)).await;
    Ok(Json(ck))
}

/// DELETE /api/panorama/checklists/{id}
async fn excluir(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    autor: Autor,
) -> Result<StatusCode, AppError> {
    exigir_tela(&state, &headers, TELA).await?;
    let sql = concat!("DELETE FROM panorama_checklists WHERE id = $1 RETURNING ", campos!());
    let ck: Option<Checklist> = sqlx::query_as(sql).bind(id).fetch_optional(state.db()?).await.map_err(|e| {
        if e.as_database_error().is_some_and(|d| d.is_foreign_key_violation()) {
            AppError::Conflito("Esta checklist está em uso em Dados P/ OP. Troque a checklist lá antes de excluir.".into())
        } else {
            e.into()
        }
    })?;
    let ck = ck.ok_or_else(nao_existe)?;
    state.hub.dados_mudaram("checklists", origem(&headers));
    registrar(&state, &autor, "checklist_excluida", detalhe(&ck)).await;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: i64, descricao: &str, opcoes: &[&str]) -> Item {
        Item { id, descricao: descricao.into(), opcoes: opcoes.iter().map(|o| o.to_string()).collect() }
    }

    fn campos() -> Campos {
        Campos {
            nome: "  Setup de máquina ".into(),
            descricao: String::new(),
            criticidades: vec![3, 1, 3],
            itens: vec![item(1, " Molde limpo? ", &["Sim", " Não ", "sim", "", "Não aplica"])],
        }
    }

    #[test]
    fn valida_e_arruma_os_campos() {
        let mut c = campos();
        validar(&mut c).unwrap();
        assert_eq!(c.nome, "Setup de máquina");
        assert_eq!(c.criticidades, [1, 3]);
        assert_eq!(c.itens[0], item(1, "Molde limpo?", &["Sim", "Não", "Não aplica"]));
    }

    #[test]
    fn recusa_campos_invalidos() {
        let erro = |f: fn(&mut Campos)| {
            let mut c = campos();
            f(&mut c);
            validar(&mut c).is_err()
        };
        assert!(erro(|c| c.nome = "  ".into()));
        assert!(erro(|c| c.criticidades = vec![7]));
        assert!(erro(|c| c.itens.clear()));
        assert!(erro(|c| c.itens[0].descricao = " ".into()));
        assert!(erro(|c| c.itens[0].opcoes = vec![" ".into()]));
        assert!(erro(|c| c.itens.push(item(1, "Outro", &["Ok"]))), "id repetido");
        assert!(erro(|c| c.itens[0].id = 0));
    }
}
