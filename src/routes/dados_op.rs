//! Dados p/ OP do Panorama de Injetados (tela Qualidade): criticidade, tipo de
//! volume, quantidade por volume e atenções de um ou mais produtos.
//!
//! - `GET    /api/panorama/dados-op`                 — todos os registros
//! - `GET    /api/panorama/dados-op/produto/{cod}`   — o registro do produto (404 se não tem)
//! - `POST   /api/panorama/dados-op`                 — cria
//! - `PUT    /api/panorama/dados-op/{id}`            — troca tudo (inclusive os produtos)
//! - `DELETE /api/panorama/dados-op/{id}`
//!
//! Ler é livre (o terminal de operação lê sem conta). Gravar exige uma conta
//! do Panorama com a tela "qualidade". Cada produto fica em no máximo um
//! registro. Mudanças são avisadas em `/api/notificacoes` (recurso `dados_op`).
//! Cada gravação que muda algo cria uma versão nova (ver `versoes`).

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, put},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;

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
const MAX_ATENCOES: usize = 4000;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/panorama/dados-op", get(listar).post(criar))
        .route("/panorama/dados-op/produto/{cod}", get(do_produto))
        .route("/panorama/dados-op/{id}", put(atualizar).delete(excluir))
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct DadoOp {
    id: i64,
    /// Códigos (eGestor) dos produtos, em ordem.
    produtos: Vec<i64>,
    criticidade: i16,
    /// Checklist chamada pela criticidade (`/api/panorama/checklists`).
    checklist_criticidade: Option<i64>,
    /// Checklist de setup.
    checklist_setup: Option<i64>,
    /// FIQI dos produtos (`/api/panorama/fiqi`).
    fiqi: Option<i64>,
    tipo_volume: i64,
    qtd_volume: f64,
    atencoes: String,
    criado_em: DateTime<Utc>,
    atualizado_em: DateTime<Utc>,
    atualizado_por: Option<String>,
    /// 1, 2, 3... (ver `versoes`).
    versao: i32,
}

impl DadoOp {
    /// Os campos já são os que estão gravados (salvar não muda nada).
    fn igual(&self, c: &Campos) -> bool {
        self.produtos == c.produtos
            && self.criticidade == c.criticidade
            && self.checklist_criticidade == c.checklist_criticidade
            && self.checklist_setup == c.checklist_setup
            && self.fiqi == c.fiqi
            && self.tipo_volume == c.tipo_volume
            && self.qtd_volume == c.qtd_volume
            && self.atencoes == c.atencoes
    }
}

#[derive(Debug, Deserialize)]
struct Campos {
    produtos: Vec<i64>,
    criticidade: i16,
    #[serde(default)]
    checklist_criticidade: Option<i64>,
    #[serde(default)]
    checklist_setup: Option<i64>,
    #[serde(default)]
    fiqi: Option<i64>,
    tipo_volume: i64,
    qtd_volume: f64,
    #[serde(default)]
    atencoes: String,
}

/// Checklist ou FIQI apontada que não existe (foi excluída) vira 400.
fn erro_checklist(e: sqlx::Error) -> AppError {
    if e.as_database_error().is_some_and(|d| d.is_foreign_key_violation()) {
        AppError::BadRequest("A checklist ou a FIQI escolhida não existe mais. Atualize e escolha de novo.".into())
    } else {
        e.into()
    }
}

/// Começo das consultas de `DadoOp` (o sqlx só aceita SQL fixo: monta com `concat!`).
macro_rules! select {
    () => {
        "SELECT d.id, d.criticidade, d.checklist_criticidade, d.checklist_setup, d.fiqi, d.tipo_volume, d.qtd_volume, d.atencoes,
        d.criado_em, d.atualizado_em, d.atualizado_por, d.versao,
        COALESCE(array_agg(i.cod_produto ORDER BY i.cod_produto) FILTER (WHERE i.cod_produto IS NOT NULL), '{}') AS produtos
    FROM panorama_dados_op d LEFT JOIN panorama_dados_op_itens i ON i.dado_op_id = d.id "
    };
}

/// Confere os campos e devolve os produtos sem repetição, em ordem.
fn validar(c: &mut Campos) -> Result<(), AppError> {
    c.produtos.sort_unstable();
    c.produtos.dedup();
    if c.produtos.is_empty() {
        return Err(AppError::BadRequest("Escolha pelo menos um item.".into()));
    }
    if !(1..=6).contains(&c.criticidade) {
        return Err(AppError::BadRequest("O nível de criticidade vai de 1 a 6.".into()));
    }
    if !c.qtd_volume.is_finite() || c.qtd_volume <= 0.0 {
        return Err(AppError::BadRequest("A quantidade por volume deve ser maior que zero.".into()));
    }
    c.atencoes = c.atencoes.trim().to_string();
    if c.atencoes.chars().count() > MAX_ATENCOES {
        return Err(AppError::BadRequest(format!("As atenções podem ter até {MAX_ATENCOES} caracteres.")));
    }
    Ok(())
}

async fn buscar<'e>(db: impl sqlx::PgExecutor<'e>, id: i64) -> Result<Option<DadoOp>, AppError> {
    let sql = concat!(select!(), "WHERE d.id = $1 GROUP BY d.id");
    Ok(sqlx::query_as(sql).bind(id).fetch_optional(db).await?)
}

fn nao_existe() -> AppError {
    AppError::NotFound("Esse registro de dados p/ OP não existe mais.".into())
}

/// Lê o registro gravado na transação e guarda como versão nova.
async fn guardar_versao(tx: &mut sqlx::PgConnection, id: i64, autor: &Autor) -> Result<DadoOp, AppError> {
    let d = buscar(&mut *tx, id).await?.ok_or_else(nao_existe)?;
    versoes::gravar(tx, versoes::DADOS_OP, id, d.versao, &d, autor.usuario.as_deref()).await?;
    Ok(d)
}

/// GET /api/panorama/dados-op — todos, do mais antigo ao mais novo.
async fn listar(State(state): State<AppState>) -> Result<Json<Vec<DadoOp>>, AppError> {
    let sql = concat!(select!(), "GROUP BY d.id ORDER BY d.id");
    Ok(Json(sqlx::query_as(sql).fetch_all(state.db()?).await?))
}

/// GET /api/panorama/dados-op/produto/{cod}
async fn do_produto(State(state): State<AppState>, Path(cod): Path<i64>) -> Result<Json<DadoOp>, AppError> {
    let id: Option<i64> = sqlx::query_scalar("SELECT dado_op_id FROM panorama_dados_op_itens WHERE cod_produto = $1")
        .bind(cod)
        .fetch_optional(state.db()?)
        .await?;
    let nao_tem = || AppError::NotFound(format!("O produto {cod} não tem dados p/ OP."));
    let id = id.ok_or_else(nao_tem)?;
    buscar(state.db()?, id).await?.map(Json).ok_or_else(nao_tem)
}

/// Grava os produtos do registro `id` (troca os que havia). Produto que já está
/// em outro registro responde 409 com os códigos.
async fn gravar_itens(tx: &mut sqlx::PgConnection, id: i64, produtos: &[i64]) -> Result<(), AppError> {
    let ocupados: Vec<i64> = sqlx::query_scalar(
        "SELECT cod_produto FROM panorama_dados_op_itens WHERE cod_produto = ANY($1) AND dado_op_id <> $2 ORDER BY 1",
    )
    .bind(produtos)
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    if !ocupados.is_empty() {
        let lista: Vec<String> = ocupados.iter().map(i64::to_string).collect();
        return Err(AppError::Conflito(format!(
            "Estes produtos já têm dados p/ OP em outro registro: {}. Tire-os de lá antes.",
            lista.join(", ")
        )));
    }
    sqlx::query("DELETE FROM panorama_dados_op_itens WHERE dado_op_id = $1").bind(id).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO panorama_dados_op_itens (cod_produto, dado_op_id) SELECT unnest($1::BIGINT[]), $2")
        .bind(produtos)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            if e.as_database_error().and_then(|d| d.constraint()) == Some("panorama_dados_op_itens_pkey") {
                AppError::Conflito("Outra pessoa acabou de colocar um destes produtos em outro registro. Atualize e tente de novo.".into())
            } else {
                e.into()
            }
        })?;
    Ok(())
}

fn detalhe(d: &DadoOp) -> serde_json::Value {
    json!({
        "id": d.id,
        "produtos": d.produtos,
        "criticidade": d.criticidade,
        "checklist_criticidade": d.checklist_criticidade,
        "checklist_setup": d.checklist_setup,
        "fiqi": d.fiqi,
        "tipo_volume": d.tipo_volume,
        "qtd_volume": d.qtd_volume,
        "versao": d.versao,
    })
}

/// POST /api/panorama/dados-op — `{"produtos", "criticidade", "checklist_criticidade", "checklist_setup", "fiqi",
/// "tipo_volume", "qtd_volume", "atencoes"}` (as checklists e a FIQI são opcionais).
async fn criar(
    State(state): State<AppState>,
    headers: HeaderMap,
    autor: Autor,
    Json(mut c): Json<Campos>,
) -> Result<(StatusCode, Json<DadoOp>), AppError> {
    validar(&mut c)?;
    exigir_tela(&state, &headers, TELA).await?;
    let mut tx = state.db()?.begin().await?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO panorama_dados_op (criticidade, tipo_volume, qtd_volume, atencoes, atualizado_por,
             checklist_criticidade, checklist_setup, fiqi)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING id",
    )
    .bind(c.criticidade)
    .bind(c.tipo_volume)
    .bind(c.qtd_volume)
    .bind(&c.atencoes)
    .bind(&autor.usuario)
    .bind(c.checklist_criticidade)
    .bind(c.checklist_setup)
    .bind(c.fiqi)
    .fetch_one(&mut *tx)
    .await
    .map_err(erro_checklist)?;
    gravar_itens(&mut tx, id, &c.produtos).await?;
    let d = guardar_versao(&mut tx, id, &autor).await?;
    tx.commit().await?;
    state.hub.dados_mudaram("dados_op", origem(&headers));
    registrar(&state, &autor, "dado_op_criado", detalhe(&d)).await;
    Ok((StatusCode::CREATED, Json(d)))
}

/// PUT /api/panorama/dados-op/{id} — mesmos campos do POST; troca tudo. Se algo
/// mudou, soma 1 à versão; se não, devolve o registro como está.
async fn atualizar(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    autor: Autor,
    Json(mut c): Json<Campos>,
) -> Result<Json<DadoOp>, AppError> {
    validar(&mut c)?;
    exigir_tela(&state, &headers, TELA).await?;
    let mut tx = state.db()?.begin().await?;
    // Trava o registro: duas gravações ao mesmo tempo não pegam a mesma versão.
    sqlx::query("SELECT 1 FROM panorama_dados_op WHERE id = $1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(nao_existe)?;
    let atual = buscar(&mut *tx, id).await?.ok_or_else(nao_existe)?;
    if atual.igual(&c) {
        return Ok(Json(atual));
    }
    let achou = sqlx::query(
        "UPDATE panorama_dados_op SET criticidade = $2, tipo_volume = $3, qtd_volume = $4, atencoes = $5,
             atualizado_por = $6, atualizado_em = now(), checklist_criticidade = $7, checklist_setup = $8,
             fiqi = $9, versao = versao + 1
         WHERE id = $1",
    )
    .bind(id)
    .bind(c.criticidade)
    .bind(c.tipo_volume)
    .bind(c.qtd_volume)
    .bind(&c.atencoes)
    .bind(&autor.usuario)
    .bind(c.checklist_criticidade)
    .bind(c.checklist_setup)
    .bind(c.fiqi)
    .execute(&mut *tx)
    .await
    .map_err(erro_checklist)?
    .rows_affected()
        > 0;
    if !achou {
        return Err(nao_existe());
    }
    gravar_itens(&mut tx, id, &c.produtos).await?;
    let d = guardar_versao(&mut tx, id, &autor).await?;
    tx.commit().await?;
    state.hub.dados_mudaram("dados_op", origem(&headers));
    registrar(&state, &autor, "dado_op_alterado", detalhe(&d)).await;
    Ok(Json(d))
}

/// DELETE /api/panorama/dados-op/{id}
async fn excluir(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    autor: Autor,
) -> Result<StatusCode, AppError> {
    exigir_tela(&state, &headers, TELA).await?;
    let d = buscar(state.db()?, id).await?.ok_or_else(nao_existe)?;
    sqlx::query("DELETE FROM panorama_dados_op WHERE id = $1").bind(id).execute(state.db()?).await?;
    state.hub.dados_mudaram("dados_op", origem(&headers));
    registrar(&state, &autor, "dado_op_excluido", detalhe(&d)).await;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn campos() -> Campos {
        Campos {
            produtos: vec![3, 1, 3],
            criticidade: 2,
            checklist_criticidade: None,
            checklist_setup: Some(1),
            fiqi: None,
            tipo_volume: 9,
            qtd_volume: 50.0,
            atencoes: "  cuidado  ".into(),
        }
    }

    #[test]
    fn valida_e_arruma_os_campos() {
        let mut c = campos();
        validar(&mut c).unwrap();
        assert_eq!(c.produtos, [1, 3]);
        assert_eq!(c.atencoes, "cuidado");
    }

    #[test]
    fn recusa_campos_invalidos() {
        let erro = |f: fn(&mut Campos)| {
            let mut c = campos();
            f(&mut c);
            validar(&mut c).is_err()
        };
        assert!(erro(|c| c.produtos.clear()));
        assert!(erro(|c| c.criticidade = 0));
        assert!(erro(|c| c.criticidade = 7));
        assert!(erro(|c| c.qtd_volume = 0.0));
        assert!(erro(|c| c.qtd_volume = f64::NAN));
        assert!(erro(|c| c.atencoes = "x".repeat(MAX_ATENCOES + 1)));
    }
}
