//! FIQI - Ficha de Inspeção de Qualidade Individual do Panorama de Injetados
//! (tela Qualidade): nome, ferramentas necessárias (produtos do eGestor), o que
//! inspecionar na peça, como operar a máquina, observações e anexos (fotos dos
//! produtos, de como fazer, desenhos técnicos...).
//!
//! - `GET    /api/panorama/fiqi`                — todas, por nome
//! - `GET    /api/panorama/fiqi/{id}`
//! - `POST   /api/panorama/fiqi`                — cria
//! - `PUT    /api/panorama/fiqi/{id}`           — troca tudo
//! - `DELETE /api/panorama/fiqi/{id}`
//! - `POST   /api/panorama/fiqi/anexos?nome=x`  — envia um arquivo (corpo = bytes do
//!   arquivo, `Content-Type` = tipo dele); devolve `{"id", "nome", "tipo", "tamanho"}`
//! - `GET    /api/panorama/fiqi/anexos/{id}`    — o arquivo, com o tipo dele
//!
//! Ler é livre (o terminal de operação lê sem conta). Gravar e enviar anexos
//! exige uma conta do Panorama com a tela "qualidade". A FIQI guarda os anexos
//! pelo id (o arquivo é enviado antes, ao escolher). Cada anexo tem uma descrição
//! opcional, guardada na FIQI (entra nas versões). Mudanças são avisadas em
//! `/api/notificacoes` (recurso `fiqi`). Cada gravação que muda algo cria uma
//! versão nova (ver `versoes`); FIQI em uso em Dados P/ OP não pode ser excluída.
//! Anexos não são apagados: as versões antigas continuam apontando para eles.

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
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
const MAX_NOME: usize = 120;
const MAX_TEXTO: usize = 20_000;
const MAX_FERRAMENTAS: usize = 200;
const MAX_ANEXOS: usize = 100;
const MAX_NOME_ARQUIVO: usize = 200;
const MAX_DESCRICAO_ANEXO: usize = 500;
/// Maior arquivo aceito.
pub const MAX_ANEXO: usize = 40 * 1024 * 1024;
/// Tipos de arquivo aceitos como anexo.
const TIPOS: [&str; 7] = ["image/jpeg", "image/png", "image/gif", "image/bmp", "image/webp", "image/tiff", "application/pdf"];

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/panorama/fiqi", get(listar).post(criar))
        // Um pouco acima do maior arquivo (o limite geral do servidor é menor).
        .route("/panorama/fiqi/anexos", post(enviar_anexo).layer(DefaultBodyLimit::max(MAX_ANEXO + 1024 * 1024)))
        .route("/panorama/fiqi/anexos/{id}", get(ler_anexo))
        .route("/panorama/fiqi/{id}", get(ler).put(atualizar).delete(excluir))
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct Fiqi {
    id: i64,
    nome: String,
    ferramentas: Vec<i64>,
    inspecao: String,
    operacao: String,
    observacoes: String,
    anexos: Value,
    criado_em: DateTime<Utc>,
    atualizado_em: DateTime<Utc>,
    atualizado_por: Option<String>,
    /// 1, 2, 3... (ver `versoes`).
    versao: i32,
}

/// Anexo como aparece na FIQI (sem os bytes).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, sqlx::FromRow)]
struct Anexo {
    id: i64,
    nome: String,
    tipo: String,
    tamanho: i32,
    /// O que o anexo mostra (ex.: "vista de frente", "cota do furo"). É da FIQI, não do arquivo:
    /// o mesmo arquivo pode ter descrições diferentes em FIQI diferentes.
    #[serde(default)]
    #[sqlx(default)]
    descricao: String,
}

/// Anexo como vem no POST/PUT da FIQI: `{"id", "descricao"}`, ou só o id (sem descrição).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
enum AnexoCampo {
    Id(i64),
    Completo {
        id: i64,
        #[serde(default)]
        descricao: String,
    },
}

impl AnexoCampo {
    fn id(&self) -> i64 {
        match self {
            Self::Id(id) | Self::Completo { id, .. } => *id,
        }
    }

    fn descricao(&self) -> &str {
        match self {
            Self::Id(_) => "",
            Self::Completo { descricao, .. } => descricao,
        }
    }
}

#[derive(Debug, Deserialize)]
struct Campos {
    nome: String,
    #[serde(default)]
    ferramentas: Vec<i64>,
    #[serde(default)]
    inspecao: String,
    #[serde(default)]
    operacao: String,
    #[serde(default)]
    observacoes: String,
    /// Anexos já enviados, na ordem, com a descrição de cada um.
    #[serde(default)]
    anexos: Vec<AnexoCampo>,
}

macro_rules! campos {
    () => {
        "id, nome, ferramentas, inspecao, operacao, observacoes, anexos, criado_em, atualizado_em, atualizado_por, versao"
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

/// Confere e arruma os campos (espaços, repetições). A ordem das ferramentas e dos anexos fica.
fn validar(c: &mut Campos) -> Result<(), AppError> {
    c.nome = texto(&c.nome, "o nome da FIQI", MAX_NOME, true)?;
    if c.nome.chars().any(char::is_control) {
        return Err(AppError::BadRequest("O nome da FIQI tem caracteres inválidos.".into()));
    }
    c.inspecao = texto(&c.inspecao, "a inspeção", MAX_TEXTO, false)?;
    c.operacao = texto(&c.operacao, "a operação", MAX_TEXTO, false)?;
    c.observacoes = texto(&c.observacoes, "as observações", MAX_TEXTO, false)?;
    let sem_repetir = |l: &mut Vec<i64>| {
        let mut vistos = std::collections::HashSet::new();
        l.retain(|x| vistos.insert(*x));
    };
    sem_repetir(&mut c.ferramentas);
    let mut vistos = std::collections::HashSet::new();
    c.anexos.retain(|a| vistos.insert(a.id()));
    for (i, a) in c.anexos.iter_mut().enumerate() {
        let descricao = texto(a.descricao(), &format!("a descrição do anexo {}", i + 1), MAX_DESCRICAO_ANEXO, false)?;
        *a = AnexoCampo::Completo { id: a.id(), descricao };
    }
    if c.ferramentas.len() > MAX_FERRAMENTAS {
        return Err(AppError::BadRequest(format!("Uma FIQI pode ter até {MAX_FERRAMENTAS} ferramentas.")));
    }
    if c.anexos.len() > MAX_ANEXOS {
        return Err(AppError::BadRequest(format!("Uma FIQI pode ter até {MAX_ANEXOS} anexos.")));
    }
    Ok(())
}

/// Os anexos pelos ids, na mesma ordem e com a descrição enviada; recusa id que não existe.
async fn anexos(conn: &mut sqlx::PgConnection, campos: &[AnexoCampo]) -> Result<Value, AppError> {
    let ids: Vec<i64> = campos.iter().map(AnexoCampo::id).collect();
    let achados: Vec<Anexo> = sqlx::query_as("SELECT id, nome, tipo, tamanho FROM panorama_fiqi_anexos WHERE id = ANY($1)")
        .bind(&ids)
        .fetch_all(conn)
        .await?;
    let mut lista = Vec::with_capacity(campos.len());
    for c in campos {
        let id = c.id();
        let a = achados.iter().find(|a| a.id == id).ok_or_else(|| {
            AppError::BadRequest(format!("O anexo {id} não existe no servidor. Envie o arquivo de novo."))
        })?;
        lista.push(Anexo { descricao: c.descricao().to_string(), ..a.clone() });
    }
    serde_json::to_value(lista).map_err(|e| AppError::Internal(e.to_string()))
}

/// O índice único de nome recusou a gravação.
fn nome_repetido(e: sqlx::Error, nome: &str) -> AppError {
    if e.as_database_error().and_then(|d| d.constraint()) == Some("panorama_fiqi_nome_idx") {
        AppError::BadRequest(format!("Já existe uma FIQI chamada \"{nome}\". Use outro nome."))
    } else {
        e.into()
    }
}

fn detalhe(f: &Fiqi) -> Value {
    let anexos = f.anexos.as_array().map_or(0, Vec::len);
    json!({ "id": f.id, "nome": f.nome, "ferramentas": f.ferramentas.len(), "anexos": anexos, "versao": f.versao })
}

fn nao_existe() -> AppError {
    AppError::NotFound("Essa FIQI não existe mais.".into())
}

/// GET /api/panorama/fiqi — todas, por nome.
async fn listar(State(state): State<AppState>) -> Result<Json<Vec<Fiqi>>, AppError> {
    let sql = concat!("SELECT ", campos!(), " FROM panorama_fiqi ORDER BY lower(nome)");
    Ok(Json(sqlx::query_as(sql).fetch_all(state.db()?).await?))
}

/// GET /api/panorama/fiqi/{id}
async fn ler(State(state): State<AppState>, Path(id): Path<i64>) -> Result<Json<Fiqi>, AppError> {
    let sql = concat!("SELECT ", campos!(), " FROM panorama_fiqi WHERE id = $1");
    let f: Option<Fiqi> = sqlx::query_as(sql).bind(id).fetch_optional(state.db()?).await?;
    f.map(Json).ok_or_else(nao_existe)
}

/// POST /api/panorama/fiqi — `{"nome", "ferramentas", "inspecao", "operacao", "observacoes", "anexos"}`.
async fn criar(
    State(state): State<AppState>,
    headers: HeaderMap,
    autor: Autor,
    Json(mut c): Json<Campos>,
) -> Result<(StatusCode, Json<Fiqi>), AppError> {
    validar(&mut c)?;
    exigir_tela(&state, &headers, TELA).await?;
    let mut tx = state.db()?.begin().await?;
    let anexos = anexos(&mut tx, &c.anexos).await?;
    let sql = concat!(
        "INSERT INTO panorama_fiqi (nome, ferramentas, inspecao, operacao, observacoes, anexos, atualizado_por)
         VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING ",
        campos!()
    );
    let f: Fiqi = sqlx::query_as(sql)
        .bind(&c.nome)
        .bind(&c.ferramentas)
        .bind(&c.inspecao)
        .bind(&c.operacao)
        .bind(&c.observacoes)
        .bind(&anexos)
        .bind(&autor.usuario)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| nome_repetido(e, &c.nome))?;
    versoes::gravar(&mut tx, versoes::FIQI, f.id, f.versao, &f, autor.usuario.as_deref()).await?;
    tx.commit().await?;
    state.hub.dados_mudaram("fiqi", origem(&headers));
    registrar(&state, &autor, "fiqi_criada", detalhe(&f)).await;
    Ok((StatusCode::CREATED, Json(f)))
}

/// PUT /api/panorama/fiqi/{id} — mesmos campos do POST; troca tudo. Se algo
/// mudou, soma 1 à versão; se não, devolve a FIQI como está.
async fn atualizar(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    autor: Autor,
    Json(mut c): Json<Campos>,
) -> Result<Json<Fiqi>, AppError> {
    validar(&mut c)?;
    exigir_tela(&state, &headers, TELA).await?;
    let mut tx = state.db()?.begin().await?;
    // Trava a FIQI: duas gravações ao mesmo tempo não pegam a mesma versão.
    let sql = concat!("SELECT ", campos!(), " FROM panorama_fiqi WHERE id = $1 FOR UPDATE");
    let atual: Option<Fiqi> = sqlx::query_as(sql).bind(id).fetch_optional(&mut *tx).await?;
    let atual = atual.ok_or_else(nao_existe)?;
    let anexos = anexos(&mut tx, &c.anexos).await?;
    if atual.nome == c.nome
        && atual.ferramentas == c.ferramentas
        && atual.inspecao == c.inspecao
        && atual.operacao == c.operacao
        && atual.observacoes == c.observacoes
        && atual.anexos == anexos
    {
        return Ok(Json(atual));
    }
    let sql = concat!(
        "UPDATE panorama_fiqi SET nome = $2, ferramentas = $3, inspecao = $4, operacao = $5, observacoes = $6,
             anexos = $7, atualizado_por = $8, atualizado_em = now(), versao = versao + 1
         WHERE id = $1 RETURNING ",
        campos!()
    );
    let f: Fiqi = sqlx::query_as(sql)
        .bind(id)
        .bind(&c.nome)
        .bind(&c.ferramentas)
        .bind(&c.inspecao)
        .bind(&c.operacao)
        .bind(&c.observacoes)
        .bind(&anexos)
        .bind(&autor.usuario)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| nome_repetido(e, &c.nome))?;
    versoes::gravar(&mut tx, versoes::FIQI, f.id, f.versao, &f, autor.usuario.as_deref()).await?;
    tx.commit().await?;
    state.hub.dados_mudaram("fiqi", origem(&headers));
    registrar(&state, &autor, "fiqi_alterada", detalhe(&f)).await;
    Ok(Json(f))
}

/// DELETE /api/panorama/fiqi/{id}
async fn excluir(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    autor: Autor,
) -> Result<StatusCode, AppError> {
    exigir_tela(&state, &headers, TELA).await?;
    let sql = concat!("DELETE FROM panorama_fiqi WHERE id = $1 RETURNING ", campos!());
    let f: Option<Fiqi> = sqlx::query_as(sql).bind(id).fetch_optional(state.db()?).await.map_err(|e| {
        if e.as_database_error().is_some_and(|d| d.is_foreign_key_violation()) {
            AppError::Conflito("Esta FIQI está em uso em Dados P/ OP. Troque a FIQI lá antes de excluir.".into())
        } else {
            e.into()
        }
    })?;
    let f = f.ok_or_else(nao_existe)?;
    state.hub.dados_mudaram("fiqi", origem(&headers));
    registrar(&state, &autor, "fiqi_excluida", detalhe(&f)).await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
struct NomeArquivo {
    nome: String,
}

/// Tipo do arquivo pelo `Content-Type` enviado; sem ele (ou genérico), pela extensão do nome.
fn tipo_do_arquivo(content_type: Option<&str>, nome: &str) -> Option<&'static str> {
    let enviado = content_type.map(|t| t.split(';').next().unwrap_or("").trim().to_ascii_lowercase());
    if let Some(t) = enviado.as_deref()
        && let Some(&aceito) = TIPOS.iter().find(|x| **x == t || (t == "image/jpg" && **x == "image/jpeg"))
    {
        return Some(aceito);
    }
    let ext = nome.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())?;
    Some(match ext.as_str() {
        "jpg" | "jpeg" | "jfif" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "webp" => "image/webp",
        "tif" | "tiff" => "image/tiff",
        "pdf" => "application/pdf",
        _ => return None,
    })
}

/// POST /api/panorama/fiqi/anexos?nome=arquivo.jpg — o corpo é o arquivo.
async fn enviar_anexo(
    State(state): State<AppState>,
    headers: HeaderMap,
    autor: Autor,
    Query(q): Query<NomeArquivo>,
    corpo: Bytes,
) -> Result<(StatusCode, Json<Value>), AppError> {
    exigir_tela(&state, &headers, TELA).await?;
    // Só o nome, sem pastas.
    let nome = q.nome.rsplit(['/', '\\']).next().unwrap_or("").to_string();
    let nome = texto(&nome, "o nome do arquivo", MAX_NOME_ARQUIVO, true)?;
    let content_type = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok());
    let tipo = tipo_do_arquivo(content_type, &nome).ok_or_else(|| {
        AppError::BadRequest(format!("\"{nome}\" não é um tipo aceito. Envie fotos (JPG, PNG, GIF, BMP, WEBP, TIFF) ou PDF."))
    })?;
    if corpo.is_empty() {
        return Err(AppError::BadRequest(format!("\"{nome}\" está vazio.")));
    }
    if corpo.len() > MAX_ANEXO {
        return Err(AppError::BadRequest(format!("\"{nome}\" passa de {} MB.", MAX_ANEXO / (1024 * 1024))));
    }
    let a: Anexo = sqlx::query_as(
        "INSERT INTO panorama_fiqi_anexos (nome, tipo, tamanho, dados, criado_por)
         VALUES ($1, $2, $3, $4, $5) RETURNING id, nome, tipo, tamanho",
    )
    .bind(&nome)
    .bind(tipo)
    .bind(corpo.len() as i32)
    .bind(corpo.as_ref())
    .bind(&autor.usuario)
    .fetch_one(state.db()?)
    .await?;
    Ok((StatusCode::CREATED, Json(serde_json::to_value(a).map_err(|e| AppError::Internal(e.to_string()))?)))
}

/// GET /api/panorama/fiqi/anexos/{id} — o arquivo, para mostrar ou baixar.
async fn ler_anexo(State(state): State<AppState>, Path(id): Path<i64>) -> Result<Response, AppError> {
    let a: Option<(String, String, Vec<u8>)> = sqlx::query_as("SELECT nome, tipo, dados FROM panorama_fiqi_anexos WHERE id = $1")
        .bind(id)
        .fetch_optional(state.db()?)
        .await?;
    let (nome, tipo, dados) = a.ok_or_else(|| AppError::NotFound("Esse anexo não existe.".into()))?;
    let mut resp = dados.into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_str(&tipo).unwrap_or(HeaderValue::from_static("application/octet-stream")));
    // O nome vai codificado (pode ter acento); os arquivos não mudam: o cliente pode guardar.
    let nome_ascii: String = nome.chars().map(|c| if c.is_ascii_graphic() && c != '"' || c == ' ' { c } else { '_' }).collect();
    if let Ok(v) = HeaderValue::from_str(&format!("inline; filename=\"{nome_ascii}\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=31536000, immutable"));
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn campos() -> Campos {
        Campos {
            nome: "  FIQI Tampa preta ".into(),
            ferramentas: vec![3, 1, 3],
            inspecao: " rebarba ".into(),
            operacao: String::new(),
            observacoes: String::new(),
            anexos: vec![AnexoCampo::Id(7), AnexoCampo::Id(7), AnexoCampo::Completo { id: 2, descricao: "  vista de frente ".into() }],
        }
    }

    #[test]
    fn valida_e_arruma_os_campos() {
        let mut c = campos();
        validar(&mut c).unwrap();
        assert_eq!(c.nome, "FIQI Tampa preta");
        assert_eq!(c.ferramentas, [3, 1], "sem repetir, na ordem escolhida");
        assert_eq!(
            c.anexos,
            [AnexoCampo::Completo { id: 7, descricao: String::new() }, AnexoCampo::Completo { id: 2, descricao: "vista de frente".into() }]
        );
        assert_eq!(c.inspecao, "rebarba");
    }

    #[test]
    fn recusa_campos_invalidos() {
        let erro = |f: fn(&mut Campos)| {
            let mut c = campos();
            f(&mut c);
            validar(&mut c).is_err()
        };
        assert!(erro(|c| c.nome = "  ".into()));
        assert!(erro(|c| c.nome = "a\nb".into()));
        assert!(erro(|c| c.inspecao = "x".repeat(MAX_TEXTO + 1)));
        assert!(erro(|c| c.anexos = (1..=(MAX_ANEXOS as i64 + 1)).map(AnexoCampo::Id).collect()));
        assert!(erro(|c| c.anexos = vec![AnexoCampo::Completo { id: 1, descricao: "x".repeat(MAX_DESCRICAO_ANEXO + 1) }]));
    }

    #[test]
    fn anexo_vem_com_ou_sem_descricao() {
        let l: Vec<AnexoCampo> = serde_json::from_str(r#"[3, {"id": 4, "descricao": "cota"}, {"id": 5}]"#).unwrap();
        assert_eq!(l.iter().map(AnexoCampo::id).collect::<Vec<_>>(), [3, 4, 5]);
        assert_eq!(l.iter().map(AnexoCampo::descricao).collect::<Vec<_>>(), ["", "cota", ""]);
    }

    #[test]
    fn tipo_do_arquivo_pelo_cabecalho_ou_extensao() {
        assert_eq!(tipo_do_arquivo(Some("image/png"), "x"), Some("image/png"));
        assert_eq!(tipo_do_arquivo(Some("image/jpg"), "x"), Some("image/jpeg"));
        assert_eq!(tipo_do_arquivo(Some("application/octet-stream"), "Foto.JPG"), Some("image/jpeg"));
        assert_eq!(tipo_do_arquivo(None, "desenho.pdf"), Some("application/pdf"));
        assert_eq!(tipo_do_arquivo(None, "planilha.xlsx"), None);
        assert_eq!(tipo_do_arquivo(None, "sem_extensao"), None);
    }
}
