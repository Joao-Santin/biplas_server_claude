//! Contas do Panorama de Injetados: só entra no programa quem tem conta.
//!
//! - A primeira conta criada é a do administrador: já entra autorizada e abre
//!   todas as telas.
//! - As outras ficam pendentes até o administrador autorizar, e abrem só as
//!   telas que ele liberar (`telas`).
//! - Ao entrar, o programa recebe um token de sessão e o manda em
//!   `Authorization: Bearer <token>` nas rotas de conta.
//!
//! Mudanças nas contas são avisadas em `/api/notificacoes` (recurso `contas`):
//! cada programa relê a própria conta (as permissões valem na hora) e o do
//! administrador relê a lista.

use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header::AUTHORIZATION},
    routing::{get, post, put},
};
use chrono::{DateTime, Utc};
use password_hash::{
    SaltString,
    rand_core::{OsRng, RngCore},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    error::AppError,
    routes::historico::{Autor, registrar},
    sincronizacao::origem,
    state::AppState,
};

/// Telas que o administrador pode liberar. "Geral" (em Configurações) é de
/// todos; "Permissões", só do administrador.
pub const TELAS: [&str; 9] =
    ["resumo", "necessidades", "mao_de_obra", "ops", "alertas", "produtos", "qualidade", "historico", "ativos"];
/// Liberadas numa conta nova (o administrador muda antes ou depois de autorizar).
const TELAS_INICIAIS: [&str; 6] = ["resumo", "necessidades", "mao_de_obra", "ops", "alertas", "produtos"];

/// Colunas de `Conta`, para montar as consultas com `concat!` (o sqlx só aceita SQL fixo).
macro_rules! campos {
    () => {
        "id, usuario, admin, aprovado, telas, criado_em, aprovado_em"
    };
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/panorama/contas", get(listar))
        .route("/panorama/contas/estado", get(estado))
        .route("/panorama/contas/cadastro", post(cadastrar))
        .route("/panorama/contas/entrar", post(entrar))
        .route("/panorama/contas/sair", post(sair))
        .route("/panorama/contas/eu", get(eu))
        .route("/panorama/contas/{id}", put(alterar).delete(excluir))
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Conta {
    pub(crate) id: i64,
    usuario: String,
    admin: bool,
    aprovado: bool,
    telas: Vec<String>,
    criado_em: DateTime<Utc>,
    aprovado_em: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
struct Sessao {
    token: String,
    conta: Conta,
}

#[derive(Deserialize)]
struct Credenciais {
    usuario: String,
    senha: String,
}

// ---- Senhas e sessões --------------------------------------------------------

/// Confere o que foi digitado no cadastro. Devolve (usuário, senha).
fn validar(c: Credenciais) -> Result<(String, String), AppError> {
    let usuario = c.usuario.trim().to_string();
    let n = usuario.chars().count();
    if !(2..=40).contains(&n) {
        return Err(AppError::BadRequest("O usuário deve ter de 2 a 40 caracteres.".into()));
    }
    if usuario.chars().any(char::is_control) {
        return Err(AppError::BadRequest("O usuário tem caracteres inválidos.".into()));
    }
    if c.senha.chars().count() < 4 {
        return Err(AppError::BadRequest("A senha deve ter pelo menos 4 caracteres.".into()));
    }
    if c.senha.len() > 200 {
        return Err(AppError::BadRequest("A senha é longa demais.".into()));
    }
    Ok((usuario, c.senha))
}

/// Argon2 leva alguns milissegundos de CPU: roda fora das threads do tokio.
async fn proteger_senha(senha: String) -> Result<String, AppError> {
    tokio::task::spawn_blocking(move || {
        let sal = SaltString::generate(&mut OsRng);
        Argon2::default().hash_password(senha.as_bytes(), &sal).map(|h| h.to_string())
    })
    .await
    .map_err(|e| AppError::Internal(format!("não consegui proteger a senha: {e}")))?
    .map_err(|e| AppError::Internal(format!("não consegui proteger a senha: {e}")))
}

async fn senha_confere(senha: String, hash: String) -> bool {
    tokio::task::spawn_blocking(move || {
        PasswordHash::new(&hash).is_ok_and(|h| Argon2::default().verify_password(senha.as_bytes(), &h).is_ok())
    })
    .await
    .unwrap_or(false)
}

/// Cria a sessão e devolve o token (32 bytes aleatórios em hexadecimal).
async fn abrir_sessao<'e>(ex: impl sqlx::PgExecutor<'e>, usuario_id: i64) -> Result<String, AppError> {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    sqlx::query("INSERT INTO panorama_sessoes (token, usuario_id) VALUES ($1, $2)")
        .bind(&token)
        .bind(usuario_id)
        .execute(ex)
        .await?;
    Ok(token)
}

fn token(headers: &HeaderMap) -> Option<&str> {
    let t = headers.get(AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ")?.trim();
    (!t.is_empty()).then_some(t)
}

/// Conta dona do token da requisição.
pub(crate) async fn conta_da_sessao(state: &AppState, headers: &HeaderMap) -> Result<Conta, AppError> {
    let token = token(headers).ok_or_else(|| AppError::NaoAutenticado("Entre com a sua conta.".into()))?;
    let conta: Option<Conta> = sqlx::query_as(concat!(
        "WITH s AS (UPDATE panorama_sessoes SET usada_em = now() WHERE token = $1 RETURNING usuario_id)
         SELECT ", campos!(), " FROM panorama_usuarios WHERE id = (SELECT usuario_id FROM s)"
    ))
    .bind(token)
    .fetch_optional(state.db()?)
    .await?;
    let conta = conta.ok_or_else(|| AppError::NaoAutenticado("Sessão encerrada. Entre de novo.".into()))?;
    if !conta.aprovado {
        return Err(AppError::Proibido("Sua conta não está autorizada pelo administrador.".into()));
    }
    Ok(conta)
}

/// Conta da sessão, se ela pode abrir a tela (o administrador abre todas).
pub(crate) async fn exigir_tela(state: &AppState, headers: &HeaderMap, tela: &str) -> Result<Conta, AppError> {
    let conta = conta_da_sessao(state, headers).await?;
    if !conta.admin && !conta.telas.iter().any(|t| t == tela) {
        return Err(AppError::Proibido(format!("Sua conta não tem acesso à tela \"{tela}\". Peça ao administrador.")));
    }
    Ok(conta)
}

async fn exigir_admin(state: &AppState, headers: &HeaderMap) -> Result<Conta, AppError> {
    let conta = conta_da_sessao(state, headers).await?;
    if !conta.admin {
        return Err(AppError::Proibido("Só o administrador pode ver e mudar as permissões.".into()));
    }
    Ok(conta)
}

async fn buscar(state: &AppState, id: i64) -> Result<Conta, AppError> {
    let conta: Option<Conta> = sqlx::query_as(concat!("SELECT ", campos!(), " FROM panorama_usuarios WHERE id = $1"))
        .bind(id)
        .fetch_optional(state.db()?)
        .await?;
    conta.ok_or_else(|| AppError::NotFound("Essa conta não existe mais.".into()))
}

/// Só as telas conhecidas, sem repetir, na ordem de `TELAS`.
fn telas_validas(pedidas: &[String]) -> Vec<String> {
    TELAS.iter().filter(|t| pedidas.iter().any(|p| p == *t)).map(|t| t.to_string()).collect()
}

// ---- Rotas -------------------------------------------------------------------

/// GET /api/panorama/contas/estado — `{"tem_contas": false}` = a próxima conta
/// criada será a do administrador.
async fn estado(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let tem: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM panorama_usuarios)").fetch_one(state.db()?).await?;
    Ok(Json(json!({ "tem_contas": tem })))
}

/// POST /api/panorama/contas/cadastro — `{"usuario", "senha"}`. A primeira conta
/// vira administradora e já entra (`sessao`); as outras ficam `pendente`.
async fn cadastrar(
    State(state): State<AppState>,
    headers: HeaderMap,
    autor: Autor,
    Json(c): Json<Credenciais>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let (usuario, senha) = validar(c)?;
    let hash = proteger_senha(senha).await?;
    let mut tx = state.db()?.begin().await?;
    // Dois cadastros ao mesmo tempo num banco vazio não podem virar os dois "o primeiro".
    sqlx::query("LOCK TABLE panorama_usuarios IN SHARE ROW EXCLUSIVE MODE").execute(&mut *tx).await?;
    let primeira: bool =
        sqlx::query_scalar("SELECT NOT EXISTS (SELECT 1 FROM panorama_usuarios)").fetch_one(&mut *tx).await?;
    let existe: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM panorama_usuarios WHERE lower(usuario) = lower($1))")
        .bind(&usuario)
        .fetch_one(&mut *tx)
        .await?;
    if existe {
        return Err(AppError::BadRequest(format!("Já existe uma conta com o usuário \"{usuario}\".")));
    }
    let telas: Vec<String> = if primeira { TELAS.to_vec() } else { TELAS_INICIAIS.to_vec() }.into_iter().map(String::from).collect();
    let conta: Conta = sqlx::query_as(concat!(
        "INSERT INTO panorama_usuarios (usuario, senha_hash, admin, aprovado, telas, aprovado_em)
         VALUES ($1, $2, $3, $3, $4, CASE WHEN $3 THEN now() END)
         RETURNING ", campos!()
    ))
    .bind(&usuario)
    .bind(&hash)
    .bind(primeira)
    .bind(&telas)
    .fetch_one(&mut *tx)
    .await?;
    let token = if primeira { Some(abrir_sessao(&mut *tx, conta.id).await?) } else { None };
    tx.commit().await?;

    state.hub.dados_mudaram("contas", origem(&headers));
    let autor = Autor { usuario: Some(conta.usuario.clone()), ..autor };
    registrar(&state, &autor, "conta_criada", json!({ "usuario": conta.usuario, "admin": conta.admin })).await;
    let sessao = token.map(|token| Sessao { token, conta });
    Ok((StatusCode::CREATED, Json(json!({ "pendente": !primeira, "sessao": sessao }))))
}

/// POST /api/panorama/contas/entrar — `{"usuario", "senha"}` → `{"token", "conta"}`.
/// Conta ainda não autorizada responde 403.
async fn entrar(State(state): State<AppState>, autor: Autor, Json(c): Json<Credenciais>) -> Result<Json<Sessao>, AppError> {
    let incorreto = || AppError::NaoAutenticado("Usuário ou senha incorretos.".into());
    let linha: Option<(i64, String)> =
        sqlx::query_as("SELECT id, senha_hash FROM panorama_usuarios WHERE lower(usuario) = lower($1)")
            .bind(c.usuario.trim())
            .fetch_optional(state.db()?)
            .await?;
    let Some((id, hash)) = linha else { return Err(incorreto()) };
    if !senha_confere(c.senha, hash).await {
        return Err(incorreto());
    }
    let conta = buscar(&state, id).await?;
    if !conta.aprovado {
        return Err(AppError::Proibido("Sua conta ainda não foi autorizada pelo administrador.".into()));
    }
    let token = abrir_sessao(state.db()?, id).await?;
    let autor = Autor { usuario: Some(conta.usuario.clone()), ..autor };
    registrar(&state, &autor, "entrou", json!({})).await;
    Ok(Json(Sessao { token, conta }))
}

/// POST /api/panorama/contas/sair — encerra a sessão do token.
async fn sair(State(state): State<AppState>, headers: HeaderMap) -> Result<StatusCode, AppError> {
    if let Some(t) = token(&headers) {
        sqlx::query("DELETE FROM panorama_sessoes WHERE token = $1").bind(t).execute(state.db()?).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// GET /api/panorama/contas/eu — a conta da sessão (com as telas liberadas).
async fn eu(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<Conta>, AppError> {
    Ok(Json(conta_da_sessao(&state, &headers).await?))
}

/// GET /api/panorama/contas — todas as contas (só o administrador): ele
/// primeiro, depois as pendentes.
async fn listar(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<Vec<Conta>>, AppError> {
    exigir_admin(&state, &headers).await?;
    let lista = sqlx::query_as(concat!(
        "SELECT ", campos!(), " FROM panorama_usuarios ORDER BY admin DESC, aprovado, lower(usuario)"
    ))
    .fetch_all(state.db()?)
    .await?;
    Ok(Json(lista))
}

#[derive(Deserialize)]
struct Alteracao {
    aprovado: Option<bool>,
    telas: Option<Vec<String>>,
}

/// PUT /api/panorama/contas/{id} — `{"aprovado"?, "telas"?}` (só o administrador).
/// Tirar a autorização encerra as sessões da conta.
async fn alterar(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    autor: Autor,
    Json(a): Json<Alteracao>,
) -> Result<Json<Conta>, AppError> {
    exigir_admin(&state, &headers).await?;
    let antes = buscar(&state, id).await?;
    if antes.admin {
        return Err(AppError::BadRequest("O administrador sempre está autorizado e abre todas as telas.".into()));
    }
    let aprovado = a.aprovado.unwrap_or(antes.aprovado);
    let telas = a.telas.as_deref().map(telas_validas).unwrap_or_else(|| antes.telas.clone());
    let db = state.db()?;
    let conta: Conta = sqlx::query_as(concat!(
        "UPDATE panorama_usuarios
         SET aprovado = $2, telas = $3,
             aprovado_em = CASE WHEN $2 AND NOT aprovado THEN now() WHEN $2 THEN aprovado_em END
         WHERE id = $1 RETURNING ", campos!()
    ))
    .bind(id)
    .bind(aprovado)
    .bind(&telas)
    .fetch_one(db)
    .await?;
    if !conta.aprovado {
        sqlx::query("DELETE FROM panorama_sessoes WHERE usuario_id = $1").bind(id).execute(db).await?;
    }
    state.hub.dados_mudaram("contas", origem(&headers));
    let detalhe = json!({
        "usuario": conta.usuario,
        "aprovado": { "antes": antes.aprovado, "depois": conta.aprovado },
        "telas": { "antes": antes.telas, "depois": conta.telas },
    });
    registrar(&state, &autor, "conta_alterada", detalhe).await;
    Ok(Json(conta))
}

/// DELETE /api/panorama/contas/{id} — apaga a conta (recusar um cadastro ou
/// tirar alguém de vez). Só o administrador; a conta dele não pode ser apagada.
async fn excluir(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    autor: Autor,
) -> Result<StatusCode, AppError> {
    exigir_admin(&state, &headers).await?;
    let usuario: Option<String> =
        sqlx::query_scalar("DELETE FROM panorama_usuarios WHERE id = $1 AND NOT admin RETURNING usuario")
            .bind(id)
            .fetch_optional(state.db()?)
            .await?;
    let Some(usuario) = usuario else {
        return Err(AppError::BadRequest("Essa conta não existe mais ou é a do administrador.".into()));
    };
    state.hub.dados_mudaram("contas", origem(&headers));
    registrar(&state, &autor, "conta_excluida", json!({ "usuario": usuario })).await;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn so_telas_conhecidas_na_ordem() {
        let pedidas = ["ops", "xyz", "resumo", "ops"].map(String::from);
        assert_eq!(telas_validas(&pedidas), ["resumo", "ops"]);
    }

    #[test]
    fn valida_o_cadastro() {
        let c = |u: &str, s: &str| validar(Credenciais { usuario: u.into(), senha: s.into() });
        assert_eq!(c("  João ", "1234").unwrap().0, "João");
        assert!(c("J", "1234").is_err());
        assert!(c("João", "123").is_err());
    }

    #[test]
    fn senha_protegida_confere() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let h = proteger_senha("segredo".into()).await.unwrap();
            assert!(h.starts_with("$argon2"));
            assert!(senha_confere("segredo".into(), h.clone()).await);
            assert!(!senha_confere("errada".into(), h).await);
        });
    }
}
