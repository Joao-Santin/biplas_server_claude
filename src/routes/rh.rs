//! Apurador de Ponto (interface_rh3): guarda o AFD do relógio de ponto e as
//! informações adicionais do RH, para o programa abrir os dois sozinho.
//!
//! - `GET /api/rh/afd[?versao=]` devolve o arquivo (bytes como vieram do
//!   relógio). Os dados do envio vão nos headers `x-afd-versao`,
//!   `x-afd-enviado-em` (RFC 3339) e `x-afd-nome` (percent-encoding). Sem
//!   nenhum AFD ainda: `204`.
//! - `PUT /api/rh/afd` recebe o arquivo no corpo (nome em `x-afd-nome`).
//!   Reenviar o mesmo conteúdo da versão atual não cria versão nova.
//! - `GET /api/rh/info-adicional[?versao=]` → `{"versao","salvo_em","usuario","maquina","dados"}` ou `204`.
//! - `PUT /api/rh/info-adicional` com `{"versao_base", "forcar"?, "dados"}`.
//!   `versao_base` é a versão que o programa abriu: se alguém salvou outra
//!   depois, responde `409` (para não apagar o trabalho do outro) — a não ser
//!   com `"forcar": true`.
//! - `GET /api/rh/afd/versoes`, `GET /api/rh/info-adicional/versoes`: histórico de envios.
//! - `GET /api/rh/funcionarios[?tag=]`: funcionários do AFD atual com a tag
//!   de acesso (`employee_tags` das informações adicionais), para os outros
//!   programas identificarem quem é pela tag.
//!
//! Mudanças são avisadas em `/api/notificacoes` (recursos `rh_afd` e `rh_info_adicional`).

use std::collections::{HashMap, HashSet};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::{DateTime, Local, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    error::AppError,
    routes::historico::{Autor, decodificar, registrar},
    state::AppState,
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/rh/afd", get(afd_atual).put(enviar_afd))
        .route("/rh/afd/versoes", get(afd_versoes))
        .route("/rh/info-adicional", get(info_atual).put(salvar_info))
        .route("/rh/info-adicional/versoes", get(info_versoes))
        .route("/rh/funcionarios", get(funcionarios))
}

#[derive(Deserialize)]
struct Versao {
    /// Uma versão específica; sem ela, a mais recente.
    versao: Option<i64>,
}

// ---- AFD -------------------------------------------------------------------

#[derive(sqlx::FromRow)]
struct AfdArquivo {
    id: i64,
    enviado_em: DateTime<Utc>,
    nome_arquivo: Option<String>,
    conteudo: Vec<u8>,
}

/// GET /api/rh/afd[?versao=] — o arquivo, ou 204 se nunca foi enviado.
async fn afd_atual(State(state): State<AppState>, Query(q): Query<Versao>) -> Result<Response, AppError> {
    let arquivo: Option<AfdArquivo> = sqlx::query_as(
        "SELECT id, enviado_em, nome_arquivo, conteudo FROM rh_afd
         WHERE ($1::bigint IS NULL OR id = $1) ORDER BY id DESC LIMIT 1",
    )
    .bind(q.versao)
    .fetch_optional(state.db()?)
    .await?;
    let Some(a) = arquivo else {
        return match q.versao {
            Some(v) => Err(AppError::NotFound(format!("Versão {v} do AFD não existe."))),
            None => Ok(StatusCode::NO_CONTENT.into_response()),
        };
    };
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    headers.insert("x-afd-versao", HeaderValue::from(a.id));
    if let Ok(v) = HeaderValue::from_str(&a.enviado_em.to_rfc3339()) {
        headers.insert("x-afd-enviado-em", v);
    }
    if let Some(nome) = a.nome_arquivo
        && let Ok(v) = HeaderValue::from_str(&codificar(&nome))
    {
        headers.insert("x-afd-nome", v);
    }
    Ok((headers, a.conteudo).into_response())
}

/// PUT /api/rh/afd — corpo = arquivo AFD; nome do arquivo em `x-afd-nome`.
async fn enviar_afd(
    State(state): State<AppState>,
    autor: Autor,
    headers: HeaderMap,
    corpo: Bytes,
) -> Result<Json<Value>, AppError> {
    validar_afd(&corpo)?;
    let nome = headers
        .get("x-afd-nome")
        .and_then(|v| v.to_str().ok())
        .map(decodificar)
        .map(|s| s.trim().chars().take(200).collect::<String>())
        .filter(|s| !s.is_empty());
    let db = state.db()?;

    // Só grava se o conteúdo for diferente do da versão atual.
    let novo: Option<(i64, DateTime<Utc>)> = sqlx::query_as(
        "INSERT INTO rh_afd (nome_arquivo, conteudo, sha256, tamanho, usuario, maquina)
         SELECT $1, $2, encode(sha256($2), 'hex'), length($2), $3, $4
         WHERE NOT EXISTS (
             SELECT 1 FROM rh_afd
             WHERE id = (SELECT max(id) FROM rh_afd) AND sha256 = encode(sha256($2), 'hex')
         )
         RETURNING id, enviado_em",
    )
    .bind(&nome)
    .bind(&corpo[..])
    .bind(&autor.usuario)
    .bind(&autor.maquina)
    .fetch_optional(db)
    .await?;

    let (versao, enviado_em, e_novo) = match novo {
        Some((id, em)) => (id, em, true),
        None => {
            let (id, em): (i64, DateTime<Utc>) =
                sqlx::query_as("SELECT id, enviado_em FROM rh_afd ORDER BY id DESC LIMIT 1").fetch_one(db).await?;
            (id, em, false)
        }
    };
    if e_novo {
        registrar(
            &state,
            &autor,
            "rh_afd",
            json!({ "versao": versao, "nome_arquivo": nome, "tamanho": corpo.len() }),
        )
        .await;
        state.hub.dados_mudaram("rh_afd", autor.cliente_id.clone());
    }
    Ok(Json(json!({ "versao": versao, "enviado_em": enviado_em, "novo": e_novo })))
}

/// O AFD (Portaria 671) começa pelo registro de cabeçalho: tipo "1" na 10ª posição.
fn validar_afd(conteudo: &[u8]) -> Result<(), AppError> {
    let primeira = conteudo
        .split(|&b| b == b'\n')
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l))
        .find(|l| !l.is_empty());
    match primeira {
        Some(l) if l.len() > 10 && l[9] == b'1' => Ok(()),
        _ => Err(AppError::BadRequest(
            "O arquivo não parece um AFD: a primeira linha deveria ser o cabeçalho (tipo 1).".into(),
        )),
    }
}

#[derive(Serialize, sqlx::FromRow)]
struct AfdVersao {
    versao: i64,
    enviado_em: DateTime<Utc>,
    nome_arquivo: Option<String>,
    tamanho: i32,
    usuario: Option<String>,
    maquina: Option<String>,
}

/// GET /api/rh/afd/versoes — envios do AFD, mais recentes primeiro.
async fn afd_versoes(State(state): State<AppState>) -> Result<Json<Vec<AfdVersao>>, AppError> {
    let lista = sqlx::query_as(
        "SELECT id AS versao, enviado_em, nome_arquivo, tamanho, usuario, maquina
         FROM rh_afd ORDER BY id DESC LIMIT 200",
    )
    .fetch_all(state.db()?)
    .await?;
    Ok(Json(lista))
}

// ---- Informações adicionais -----------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
struct InfoVersao {
    versao: i64,
    salvo_em: DateTime<Utc>,
    usuario: Option<String>,
    maquina: Option<String>,
}

#[derive(Serialize, sqlx::FromRow)]
struct Info {
    versao: i64,
    salvo_em: DateTime<Utc>,
    usuario: Option<String>,
    maquina: Option<String>,
    dados: Value,
}

/// GET /api/rh/info-adicional[?versao=] — a versão pedida (ou a atual), ou 204 se nunca foi salva.
async fn info_atual(State(state): State<AppState>, Query(q): Query<Versao>) -> Result<Response, AppError> {
    let info: Option<Info> = sqlx::query_as(
        "SELECT id AS versao, salvo_em, usuario, maquina, dados FROM rh_info_adicional
         WHERE ($1::bigint IS NULL OR id = $1) ORDER BY id DESC LIMIT 1",
    )
    .bind(q.versao)
    .fetch_optional(state.db()?)
    .await?;
    match (info, q.versao) {
        (Some(i), _) => Ok(Json(i).into_response()),
        (None, Some(v)) => Err(AppError::NotFound(format!("Versão {v} das informações adicionais não existe."))),
        (None, None) => Ok(StatusCode::NO_CONTENT.into_response()),
    }
}

#[derive(Deserialize)]
struct Salvar {
    /// Versão que o programa abriu (`None` = abriu sem nada salvo no banco).
    versao_base: Option<i64>,
    /// Salva mesmo que outra pessoa tenha salvo depois de `versao_base`.
    #[serde(default)]
    forcar: bool,
    dados: Value,
}

/// PUT /api/rh/info-adicional — grava uma versão nova (se mudou algo).
async fn salvar_info(
    State(state): State<AppState>,
    autor: Autor,
    Json(s): Json<Salvar>,
) -> Result<Json<Value>, AppError> {
    if !s.dados.is_object() {
        return Err(AppError::BadRequest("Envie as informações adicionais como um objeto JSON.".into()));
    }
    validar_tags(&s.dados)?;

    let mut tx = state.db()?.begin().await?;
    // Um salvamento por vez: a conferência da versão e a gravação não podem se misturar.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('rh_info_adicional'))").execute(&mut *tx).await?;
    let atual: Option<(i64, DateTime<Utc>, Option<String>, bool)> = sqlx::query_as(
        "SELECT id, salvo_em, usuario, dados = $1 FROM rh_info_adicional ORDER BY id DESC LIMIT 1",
    )
    .bind(&s.dados)
    .fetch_optional(&mut *tx)
    .await?;

    if !s.forcar
        && let Some((id, em, usuario, _)) = &atual
        && s.versao_base != Some(*id)
    {
        return Err(AppError::Conflito(format!(
            "As informações adicionais foram salvas no banco por {} em {} (versão {id}), depois da versão que você abriu{}.",
            usuario.as_deref().unwrap_or("outra pessoa"),
            em.with_timezone(&Local).format("%d/%m/%Y %H:%M"),
            s.versao_base.map(|b| format!(" ({b})")).unwrap_or_default(),
        )));
    }

    // Nada mudou: não cria versão nova.
    if let Some((id, em, usuario, true)) = atual {
        tx.commit().await?;
        return Ok(Json(json!({ "versao": id, "salvo_em": em, "usuario": usuario, "novo": false })));
    }

    let (id, em): (i64, DateTime<Utc>) = sqlx::query_as(
        "INSERT INTO rh_info_adicional (dados, usuario, maquina) VALUES ($1, $2, $3) RETURNING id, salvo_em",
    )
    .bind(&s.dados)
    .bind(&autor.usuario)
    .bind(&autor.maquina)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;

    registrar(&state, &autor, "rh_info_adicional", json!({ "versao": id, "versao_base": s.versao_base, "forcado": s.forcar })).await;
    state.hub.dados_mudaram("rh_info_adicional", autor.cliente_id.clone());
    Ok(Json(json!({ "versao": id, "salvo_em": em, "usuario": autor.usuario, "novo": true })))
}

/// `employee_tags` é `{"cpf": "tag"}`; a mesma tag não pode estar com dois funcionários.
fn validar_tags(dados: &Value) -> Result<(), AppError> {
    let Some(tags) = dados.get("employee_tags") else { return Ok(()) };
    let Some(tags) = tags.as_object() else {
        return Err(AppError::BadRequest("employee_tags deve ser um objeto {\"cpf\": \"tag\"}.".into()));
    };
    let mut vistas: HashMap<String, &str> = HashMap::new();
    for (cpf, tag) in tags {
        let Some(tag) = tag.as_str() else {
            return Err(AppError::BadRequest(format!("A tag do CPF {cpf} deve ser texto.")));
        };
        if let Some(outro) = vistas.insert(tag.trim().to_lowercase(), cpf) {
            return Err(AppError::BadRequest(format!("A tag {tag} está com dois funcionários (CPF {outro} e {cpf}).")));
        }
    }
    Ok(())
}

/// GET /api/rh/info-adicional/versoes — salvamentos, mais recentes primeiro.
async fn info_versoes(State(state): State<AppState>) -> Result<Json<Vec<InfoVersao>>, AppError> {
    let lista = sqlx::query_as(
        "SELECT id AS versao, salvo_em, usuario, maquina FROM rh_info_adicional ORDER BY id DESC LIMIT 200",
    )
    .fetch_all(state.db()?)
    .await?;
    Ok(Json(lista))
}

// ---- Funcionários e tags --------------------------------------------------

#[derive(Serialize)]
struct Funcionario {
    cpf: String,
    nome: String,
    /// Tag de acesso à empresa (n.º do crachá/cartão).
    tag: Option<String>,
    /// Último dia de trabalho, se foi desligado (manual ou excluído do relógio).
    ultimo_dia: Option<NaiveDate>,
    ativo: bool,
    /// Cadastro de teste (não é funcionário de verdade).
    teste: bool,
}

#[derive(Deserialize)]
struct FiltroTag {
    tag: Option<String>,
}

/// GET /api/rh/funcionarios[?tag=] — cadastros do AFD atual com tag e situação.
async fn funcionarios(
    State(state): State<AppState>,
    Query(f): Query<FiltroTag>,
) -> Result<Json<Vec<Funcionario>>, AppError> {
    let db = state.db()?;
    let afd: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT conteudo FROM rh_afd ORDER BY id DESC LIMIT 1").fetch_optional(db).await?;
    let info: Option<Value> =
        sqlx::query_scalar("SELECT dados FROM rh_info_adicional ORDER BY id DESC LIMIT 1").fetch_optional(db).await?;
    let info = info.unwrap_or(Value::Null);

    let tag_de = |cpf: &str| info["employee_tags"][cpf].as_str().map(str::to_string);
    let desligamento = |cpf: &str| {
        info["dismissals"].as_array().and_then(|l| {
            l.iter().find(|d| d["cpf"].as_str() == Some(cpf)).map(|d| {
                let dia = d["last_day"].as_str().and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());
                (dia, d["test"].as_bool().unwrap_or(false))
            })
        })
    };
    let hoje = Local::now().date_naive();
    let filtro = f.tag.map(|t| t.trim().to_lowercase()).filter(|t| !t.is_empty());

    let mut lista: Vec<Funcionario> = cadastros_do_afd(afd.as_deref().unwrap_or_default())
        .into_iter()
        .map(|c| {
            let (manual, teste) = desligamento(&c.cpf).unwrap_or((None, false));
            let ultimo_dia = manual.or(c.excluido_em.map(|d| d - chrono::Duration::days(1)));
            Funcionario {
                tag: tag_de(&c.cpf),
                ativo: ultimo_dia.is_none_or(|d| d >= hoje),
                ultimo_dia,
                teste,
                cpf: c.cpf,
                nome: c.nome,
            }
        })
        .filter(|func| match &filtro {
            Some(t) => func.tag.as_deref().is_some_and(|x| x.trim().to_lowercase() == *t),
            None => true,
        })
        .collect();
    lista.sort_by_key(|f| f.nome.to_lowercase());
    Ok(Json(lista))
}

struct Cadastro {
    cpf: String,
    nome: String,
    excluido_em: Option<NaiveDate>,
}

/// Registros tipo 5 do AFD (inclusão/alteração/exclusão de empregado). Os
/// campos são posicionais por caractere; o arquivo é Windows-1252, que para
/// nomes coincide com o Latin-1 (cada byte é um caractere).
fn cadastros_do_afd(conteudo: &[u8]) -> Vec<Cadastro> {
    let mut vistos: HashSet<String> = HashSet::new();
    let mut lista: Vec<Cadastro> = Vec::new();
    for linha in conteudo.split(|&b| b == b'\n') {
        let c: Vec<char> = linha.iter().map(|&b| b as char).collect();
        if c.len() < 47 || c[9] != '5' {
            continue;
        }
        let campo = |a: usize, b: usize| c[a.min(c.len())..b.min(c.len())].iter().collect::<String>().trim().to_string();
        let Ok(data) = NaiveDate::parse_from_str(&campo(10, 20), "%Y-%m-%d") else { continue };
        let (op, cpf, nome) = (c[34], campo(36, 47), campo(47, 99));
        if cpf.is_empty() {
            continue;
        }
        if vistos.insert(cpf.clone()) {
            lista.push(Cadastro { cpf: cpf.clone(), nome: nome.clone(), excluido_em: None });
        }
        let Some(cad) = lista.iter_mut().find(|x| x.cpf == cpf) else { continue };
        if op == 'E' {
            cad.excluido_em = Some(data);
        } else {
            if !nome.is_empty() {
                cad.nome = nome;
            }
            cad.excluido_em = None;
        }
    }
    lista
}

/// Percent-encoding (UTF-8) para mandar texto num header: "João" → "Jo%C3%A3o".
fn codificar(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn le_cadastros_e_exclusao() {
        // Nome ocupa 52 posições (47..99).
        let linha = |nsr: &str, data: &str, op: char| format!("{nsr}5{data}T08:00:00-0300{op}043953354892{:<52}1000\n", "João Vitor");
        let afd = linha("000000005", "2025-09-12", 'I') + &linha("000000006", "2025-10-01", 'E');
        // Monta como Latin-1 (1 byte por caractere), como o relógio grava.
        let bytes: Vec<u8> = afd.chars().map(|c| c as u8).collect();
        let lista = cadastros_do_afd(&bytes);
        assert_eq!(lista.len(), 1);
        assert_eq!(lista[0].cpf, "43953354892");
        assert_eq!(lista[0].nome, "João Vitor");
        assert_eq!(lista[0].excluido_em, NaiveDate::from_ymd_opt(2025, 10, 1));
    }

    #[test]
    fn recusa_tag_repetida() {
        assert!(validar_tags(&json!({"employee_tags": {"1": "100", "2": "200"}})).is_ok());
        assert!(validar_tags(&json!({"employee_tags": {"1": "100", "2": "100"}})).is_err());
        assert!(validar_tags(&json!({})).is_ok());
    }

    #[test]
    fn valida_cabecalho_do_afd() {
        assert!(validar_afd(b"0000000001xxxxxxxx\r\n0000000023...").is_ok());
        assert!(validar_afd(b"{\"json\": true}").is_err());
    }
}
