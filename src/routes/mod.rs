mod area_trabalho;
mod checklists;
mod contas;
mod dados;
mod dados_op;
mod eventos;
mod fiqi;
pub mod historico;
mod panorama;
mod perfis;
mod rh;
mod versoes;

use axum::{
    Json, Router,
    extract::{Request, State},
    middleware::{self, Next},
    response::Response,
    routing::get,
};
use serde_json::{Value, json};

use crate::{egestor, error::AppError, sincronizacao, state::AppState, trello};

/// Monta o Router final:
///
/// - `GET /health`             — status do servidor e de cada integração
/// - `/api/egestor/*`          — gateway para a API do eGestor
/// - `/api/trello/*`           — quadro do Trello (cartões, listas, OPs)
/// - `/api/fontes`, `/api/eventos` — dados recebidos de outras fontes (PostgreSQL)
/// - `/api/panorama/contas/*` — contas e permissões do Panorama de Injetados
/// - `/api/panorama/perfis/*` — perfis de visualização (filtros e colunas) de cada conta
/// - `/api/panorama/area-de-trabalho` — janelas abertas (tela, posição, tamanho) de cada conta
/// - `/api/panorama/dados-op/*` — dados p/ OP (criticidade, volume, atenções) de cada produto
/// - `/api/panorama/checklists/*` — checklists de inspeção (modelos com itens e opções de resposta)
/// - `/api/panorama/fiqi/*` — FIQI (ficha de inspeção de qualidade individual) e os anexos dela
/// - `/api/panorama/{dados-op,checklists,fiqi}/{id}/versoes` — versões guardadas desses documentos
/// - `/api/rh/*`               — AFD e informações adicionais do Apurador de Ponto
///
/// Tudo sob `/api` exige `x-api-key` quando `API_KEY` está definida.
pub fn build(state: AppState) -> Router {
    let api = Router::new()
        .nest(egestor::PREFIX.trim_start_matches("/api"), egestor::router())
        .nest(trello::PREFIX.trim_start_matches("/api"), trello::router())
        .merge(eventos::router())
        .merge(dados::router())
        .merge(panorama::router())
        .merge(contas::router())
        .merge(perfis::router())
        .merge(area_trabalho::router())
        .merge(dados_op::router())
        .merge(checklists::router())
        .merge(fiqi::router())
        .merge(versoes::router())
        .merge(rh::router())
        .merge(historico::router())
        .merge(sincronizacao::router())
        .route_layer(middleware::from_fn_with_state(state.clone(), exigir_api_key));

    Router::new()
        .route("/health", get(health))
        .nest("/api", api)
        .with_state(state)
}

async fn exigir_api_key(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, AppError> {
    if let Some(esperada) = &state.api_key {
        let recebida = req.headers().get("x-api-key").and_then(|v| v.to_str().ok());
        if recebida != Some(&**esperada) {
            return Err(AppError::NaoAutorizado);
        }
    }
    Ok(next.run(req).await)
}

async fn health(State(state): State<AppState>) -> Json<Value> {
    let banco = match &state.db {
        None => "desativado",
        Some(pool) => match sqlx::query("SELECT 1").execute(pool).await {
            Ok(_) => "ok",
            Err(e) => {
                tracing::warn!("health: banco indisponível: {e}");
                "erro"
            }
        },
    };
    Json(json!({
        "status": "ok",
        "banco": banco,
        "egestor": state.egestor.is_some(),
        "trello": state.trello.is_some(),
    }))
}
