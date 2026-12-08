//! Área de trabalho do Panorama de Injetados: as janelas que cada conta deixou
//! abertas (tela, posição, tamanho e ordem).
//!
//! É da conta da sessão (`Authorization: Bearer`): cada conta tem a sua e só
//! ela lê e grava. O conteúdo é do programa; o servidor só confere que é um
//! objeto JSON. Mexer em janelas não vai para o histórico nem gera aviso.

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::get,
};
use serde_json::Value;

use crate::{error::AppError, routes::contas::conta_da_sessao, state::AppState};

/// Maior área aceita, em bytes do JSON: sobra para centenas de janelas.
const TAMANHO_MAXIMO: usize = 256 * 1024;

pub fn router() -> Router<AppState> {
    Router::new().route("/panorama/area-de-trabalho", get(ler).put(gravar))
}

fn config_valida(config: &Value) -> Result<(), AppError> {
    if !config.is_object() {
        return Err(AppError::BadRequest("Envie a área de trabalho como um objeto JSON.".into()));
    }
    if config.to_string().len() > TAMANHO_MAXIMO {
        return Err(AppError::BadRequest("A área de trabalho é grande demais.".into()));
    }
    Ok(())
}

/// GET /api/panorama/area-de-trabalho — a área da conta; `null` se ela nunca gravou uma.
async fn ler(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<Value>, AppError> {
    let conta = conta_da_sessao(&state, &headers).await?;
    let config: Option<Value> = sqlx::query_scalar("SELECT config FROM panorama_areas_trabalho WHERE usuario_id = $1")
        .bind(conta.id)
        .fetch_optional(state.db()?)
        .await?;
    Ok(Json(config.unwrap_or(Value::Null)))
}

/// PUT /api/panorama/area-de-trabalho — troca a área da conta pela enviada.
async fn gravar(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(config): Json<Value>,
) -> Result<StatusCode, AppError> {
    config_valida(&config)?;
    let conta = conta_da_sessao(&state, &headers).await?;
    sqlx::query(
        "INSERT INTO panorama_areas_trabalho (usuario_id, config) VALUES ($1, $2)
         ON CONFLICT (usuario_id) DO UPDATE SET config = EXCLUDED.config, atualizado_em = now()",
    )
    .bind(conta.id)
    .bind(&config)
    .execute(state.db()?)
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn so_aceita_objeto() {
        assert!(config_valida(&json!({ "janelas": [] })).is_ok());
        assert!(config_valida(&json!([])).is_err());
        assert!(config_valida(&json!("x".repeat(TAMANHO_MAXIMO + 1))).is_err());
    }
}
