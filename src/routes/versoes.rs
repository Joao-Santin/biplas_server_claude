//! Versões dos documentos da Qualidade (Dados p/ OP, checklists e FIQI).
//!
//! Cada gravação que muda o documento soma 1 à `versao` (a primeira é 1) e
//! guarda o documento inteiro em `panorama_qualidade_versoes`. Na tela a versão
//! aparece como `1.0, 1.1 ... 1.9, 2.0...` (ver [`rotulo`]). As versões ficam
//! mesmo depois que o documento é excluído: uma produção concluída guarda
//! (documento, id, versão) e a auditoria lê exatamente o que foi considerado.
//!
//! - `GET /api/panorama/dados-op/{id}/versoes`              — todas, da mais nova à mais antiga
//! - `GET /api/panorama/dados-op/{id}/versoes/{versao}`
//! - `GET /api/panorama/checklists/{id}/versoes`
//! - `GET /api/panorama/checklists/{id}/versoes/{versao}`
//! - `GET /api/panorama/fiqi/{id}/versoes`
//! - `GET /api/panorama/fiqi/{id}/versoes/{versao}`
//!
//! Ler é livre, como os próprios documentos.

use axum::{
    Json, Router,
    extract::{Path, State},
    routing::get,
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;

use crate::{error::AppError, state::AppState};

pub const DADOS_OP: &str = "dados_op";
pub const CHECKLIST: &str = "checklist";
pub const FIQI: &str = "fiqi";

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/panorama/dados-op/{id}/versoes", get(listar_dados_op))
        .route("/panorama/dados-op/{id}/versoes/{versao}", get(ler_dados_op))
        .route("/panorama/checklists/{id}/versoes", get(listar_checklist))
        .route("/panorama/checklists/{id}/versoes/{versao}", get(ler_checklist))
        .route("/panorama/fiqi/{id}/versoes", get(listar_fiqi))
        .route("/panorama/fiqi/{id}/versoes/{versao}", get(ler_fiqi))
}

/// Versão `n` (1, 2, 3...) como aparece na tela: 1 → "1.0", 10 → "1.9", 11 → "2.0".
pub fn rotulo(n: i32) -> String {
    let n = n.max(1) - 1;
    format!("{}.{}", 1 + n / 10, n % 10)
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct Versao {
    versao: i32,
    dados: Value,
    criado_em: DateTime<Utc>,
    criado_por: Option<String>,
}

/// Guarda `dados` como a versão `versao` do documento (dentro da transação da gravação).
pub async fn gravar(
    conn: &mut sqlx::PgConnection,
    documento: &str,
    doc_id: i64,
    versao: i32,
    dados: &impl Serialize,
    por: Option<&str>,
) -> Result<(), AppError> {
    let dados = serde_json::to_value(dados).map_err(|e| AppError::Internal(e.to_string()))?;
    sqlx::query(
        "INSERT INTO panorama_qualidade_versoes (documento, doc_id, versao, dados, criado_por)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(documento)
    .bind(doc_id)
    .bind(versao)
    .bind(&dados)
    .bind(por)
    .execute(conn)
    .await?;
    Ok(())
}

async fn listar(state: &AppState, documento: &str, id: i64) -> Result<Json<Vec<Versao>>, AppError> {
    let v: Vec<Versao> = sqlx::query_as(
        "SELECT versao, dados, criado_em, criado_por FROM panorama_qualidade_versoes
         WHERE documento = $1 AND doc_id = $2 ORDER BY versao DESC",
    )
    .bind(documento)
    .bind(id)
    .fetch_all(state.db()?)
    .await?;
    if v.is_empty() {
        return Err(AppError::NotFound(format!("Não há versões guardadas desse documento ({documento} {id}).")));
    }
    Ok(Json(v))
}

async fn ler(state: &AppState, documento: &str, id: i64, versao: i32) -> Result<Json<Versao>, AppError> {
    let v: Option<Versao> = sqlx::query_as(
        "SELECT versao, dados, criado_em, criado_por FROM panorama_qualidade_versoes
         WHERE documento = $1 AND doc_id = $2 AND versao = $3",
    )
    .bind(documento)
    .bind(id)
    .bind(versao)
    .fetch_optional(state.db()?)
    .await?;
    v.map(Json).ok_or_else(|| AppError::NotFound(format!("A versão {} desse documento não existe.", rotulo(versao))))
}

async fn listar_dados_op(State(s): State<AppState>, Path(id): Path<i64>) -> Result<Json<Vec<Versao>>, AppError> {
    listar(&s, DADOS_OP, id).await
}

async fn ler_dados_op(State(s): State<AppState>, Path((id, versao)): Path<(i64, i32)>) -> Result<Json<Versao>, AppError> {
    ler(&s, DADOS_OP, id, versao).await
}

async fn listar_checklist(State(s): State<AppState>, Path(id): Path<i64>) -> Result<Json<Vec<Versao>>, AppError> {
    listar(&s, CHECKLIST, id).await
}

async fn ler_checklist(State(s): State<AppState>, Path((id, versao)): Path<(i64, i32)>) -> Result<Json<Versao>, AppError> {
    ler(&s, CHECKLIST, id, versao).await
}

async fn listar_fiqi(State(s): State<AppState>, Path(id): Path<i64>) -> Result<Json<Vec<Versao>>, AppError> {
    listar(&s, FIQI, id).await
}

async fn ler_fiqi(State(s): State<AppState>, Path((id, versao)): Path<(i64, i32)>) -> Result<Json<Versao>, AppError> {
    ler(&s, FIQI, id, versao).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotulo_das_versoes() {
        let r: Vec<String> = [1, 2, 10, 11, 12, 20, 21, 101].into_iter().map(rotulo).collect();
        assert_eq!(r, ["1.0", "1.1", "1.9", "2.0", "2.1", "2.9", "3.0", "11.0"]);
    }
}
