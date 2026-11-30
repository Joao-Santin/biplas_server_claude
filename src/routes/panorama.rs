//! Dados do Panorama de Injetados guardados no banco e compartilhados por
//! todos os computadores: configuração de colunas (de cada usuário), colunas
//! personalizadas (de todos), simulações e realizado
//! parcial das OPs. Toda mudança é avisada em `/api/notificacoes`
//! (`{"tipo":"dados","recurso":...}`), para os outros panoramas abertos
//! recarregarem.

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{delete, get, put},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::types::Json as SqlJson;

use crate::{
    error::AppError,
    routes::historico::{Autor, registrar, registrar_agrupado},
    sincronizacao::origem,
    state::AppState,
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/panorama/colunas/{tabela}", get(ler_colunas).put(gravar_colunas))
        .route("/panorama/colunas/{tabela}/personalizadas/{id}", put(gravar_personalizada).delete(excluir_personalizada))
        .route("/panorama/simulacoes", get(listar_simulacoes).post(criar_simulacao))
        .route("/panorama/simulacoes/{id}", delete(excluir_simulacao))
        .route("/panorama/parciais", get(listar_parciais).put(gravar_parcial))
        .route("/panorama/parciais/lancamentos", get(listar_confirmacoes))
        .route("/panorama/parciais/{op}/{linha}/{cod_produto}", delete(excluir_parcial))
}

// ---- Colunas -----------------------------------------------------------------
// Cada usuário (cabeçalho `x-usuario`) tem a sua disposição: ordem, visibilidade
// e cores. Quem ainda não configurou parte da configuração comum de antes
// (`panorama_colunas`). As colunas personalizadas (nome e fórmula) são de todos:
// ficam em `panorama_colunas_personalizadas` e vão em `personalizadas` ao ler.

fn tabela_valida(tabela: &str) -> Result<(), AppError> {
    match tabela {
        "necessidades" | "produtos" => Ok(()),
        _ => Err(AppError::NotFound(format!("Tabela \"{tabela}\" não existe. Use necessidades ou produtos."))),
    }
}

/// Dono da configuração de colunas: o usuário; sem nome, a máquina.
fn dono_colunas(autor: &Autor) -> String {
    match (&autor.usuario, &autor.maquina) {
        (Some(u), _) => u.clone(),
        (None, Some(m)) => format!("@{m}"),
        (None, None) => String::new(),
    }
}

/// Disposição das colunas do usuário (sem as personalizadas), ou a comum.
async fn disposicao_colunas(state: &AppState, dono: &str, tabela: &str) -> Result<Option<Value>, AppError> {
    let propria: Option<Value> =
        sqlx::query_scalar("SELECT config FROM panorama_colunas_usuario WHERE usuario = $1 AND tabela = $2")
            .bind(dono)
            .bind(tabela)
            .fetch_optional(state.db()?)
            .await?;
    if propria.is_some() {
        return Ok(propria);
    }
    Ok(sqlx::query_scalar("SELECT config FROM panorama_colunas WHERE tabela = $1")
        .bind(tabela)
        .fetch_optional(state.db()?)
        .await?)
}

/// Coluna personalizada, como o programa guarda.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, sqlx::FromRow)]
struct Personalizada {
    #[serde(default)]
    id: i64,
    nome: String,
    formula: SqlJson<Vec<Value>>,
    #[serde(default = "formato_padrao")]
    formato: String,
}

fn formato_padrao() -> String {
    "Quantidade".into()
}

async fn personalizadas(state: &AppState, tabela: &str) -> Result<Vec<Personalizada>, AppError> {
    let sql = "SELECT id, nome, formula, formato FROM panorama_colunas_personalizadas WHERE tabela = $1 ORDER BY id";
    Ok(sqlx::query_as(sql).bind(tabela).fetch_all(state.db()?).await?)
}

async fn personalizada(state: &AppState, tabela: &str, id: i64) -> Result<Option<Personalizada>, AppError> {
    let sql = "SELECT id, nome, formula, formato FROM panorama_colunas_personalizadas WHERE tabela = $1 AND id = $2";
    Ok(sqlx::query_as(sql).bind(tabela).bind(id).fetch_optional(state.db()?).await?)
}

/// Disposição do usuário com as colunas personalizadas de todos. `null` se não há
/// nenhuma das duas; sem `colunas` se o usuário (e a comum) nunca foi configurado.
fn com_personalizadas(disposicao: Option<Value>, lista: &[Personalizada]) -> Value {
    let mut config = match disposicao {
        Some(Value::Object(o)) => o,
        _ if lista.is_empty() => return Value::Null,
        _ => serde_json::Map::new(),
    };
    config.remove("personalizadas");
    if !lista.is_empty() {
        config.insert("personalizadas".into(), json!(lista));
    }
    Value::Object(config)
}

/// GET /api/panorama/colunas/{tabela} — `{"colunas": [...], "personalizadas": [...]}`
/// de quem pede, ou `null` se não há nada (o programa usa o padrão).
async fn ler_colunas(State(state): State<AppState>, Path(tabela): Path<String>, autor: Autor) -> Result<Json<Value>, AppError> {
    tabela_valida(&tabela)?;
    let disposicao = disposicao_colunas(&state, &dono_colunas(&autor), &tabela).await?;
    Ok(Json(com_personalizadas(disposicao, &personalizadas(&state, &tabela).await?)))
}

/// PUT /api/panorama/colunas/{tabela} — corpo `{"colunas": [["Material", true], ...]}`.
/// Grava só para quem pede. `personalizadas` no corpo é ignorado: as colunas
/// personalizadas mudam por `/personalizadas/{id}`.
async fn gravar_colunas(
    State(state): State<AppState>,
    Path(tabela): Path<String>,
    headers: HeaderMap,
    autor: Autor,
    Json(mut config): Json<Value>,
) -> Result<StatusCode, AppError> {
    tabela_valida(&tabela)?;
    if !config["colunas"].is_array() {
        return Err(AppError::BadRequest("Envie {\"colunas\": [[\"Nome\", true], ...]}.".into()));
    }
    if let Some(o) = config.as_object_mut() {
        o.remove("personalizadas");
    }
    let dono = dono_colunas(&autor);
    let antes = disposicao_colunas(&state, &dono, &tabela).await?;
    sqlx::query(
        "INSERT INTO panorama_colunas_usuario (usuario, tabela, config) VALUES ($1, $2, $3)
         ON CONFLICT (usuario, tabela) DO UPDATE SET config = EXCLUDED.config, atualizado_em = now()",
    )
    .bind(&dono)
    .bind(&tabela)
    .bind(&config)
    .execute(state.db()?)
    .await?;
    state.hub.dados_mudaram("colunas", origem(&headers));
    // A configuração inteira (ordem, visibilidade e cores), para o histórico mostrar o que
    // mudou; com as personalizadas de agora nas duas, para ele saber o nome delas.
    let lista = personalizadas(&state, &tabela).await?;
    let detalhe = json!({
        "tabela": tabela,
        "antes": com_personalizadas(antes, &lista),
        "depois": com_personalizadas(Some(config), &lista),
    });
    registrar_agrupado(&state, &autor, "colunas", json!({ "tabela": tabela }), ("antes", "depois"), detalhe).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Registra no histórico a criação, alteração ou exclusão de uma coluna personalizada,
/// no formato das colunas (`antes`/`depois` só com a lista `personalizadas`).
async fn registrar_personalizada(
    state: &AppState,
    autor: &Autor,
    tabela: &str,
    antes: Option<&Personalizada>,
    depois: Option<&Personalizada>,
) {
    let lista = |p: Option<&Personalizada>| json!({ "personalizadas": p.into_iter().collect::<Vec<_>>() });
    let detalhe = json!({ "tabela": tabela, "antes": lista(antes), "depois": lista(depois) });
    registrar(state, autor, "coluna_personalizada", detalhe).await;
}

/// PUT /api/panorama/colunas/{tabela}/personalizadas/{id} — cria ou altera a coluna para
/// todos. Corpo `{"nome": "Necessidade", "formula": [...], "formato": "Quantidade"}`.
async fn gravar_personalizada(
    State(state): State<AppState>,
    Path((tabela, id)): Path<(String, i64)>,
    headers: HeaderMap,
    autor: Autor,
    Json(mut nova): Json<Personalizada>,
) -> Result<StatusCode, AppError> {
    tabela_valida(&tabela)?;
    nova.id = id;
    nova.nome = nova.nome.trim().to_string();
    if id < 0 || nova.nome.is_empty() || nova.formula.0.is_empty() {
        return Err(AppError::BadRequest("Envie o nome e a fórmula da coluna.".into()));
    }
    let antes = personalizada(&state, &tabela, id).await?;
    if antes.as_ref() == Some(&nova) {
        return Ok(StatusCode::NO_CONTENT);
    }
    let gravou = sqlx::query(
        "INSERT INTO panorama_colunas_personalizadas (tabela, id, nome, formula, formato, criado_por)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (tabela, id) DO UPDATE SET nome = EXCLUDED.nome, formula = EXCLUDED.formula,
             formato = EXCLUDED.formato, atualizado_em = now()",
    )
    .bind(&tabela)
    .bind(id)
    .bind(&nova.nome)
    .bind(&nova.formula)
    .bind(&nova.formato)
    .bind(dono_colunas(&autor))
    .execute(state.db()?)
    .await;
    if let Err(sqlx::Error::Database(e)) = &gravou
        && e.is_unique_violation()
    {
        return Err(AppError::Conflito(format!("Já existe uma coluna chamada \"{}\".", nova.nome)));
    }
    gravou?;
    state.hub.dados_mudaram("colunas", origem(&headers));
    registrar_personalizada(&state, &autor, &tabela, antes.as_ref(), Some(&nova)).await;
    Ok(StatusCode::NO_CONTENT)
}

/// DELETE /api/panorama/colunas/{tabela}/personalizadas/{id} — exclui a coluna para todos.
async fn excluir_personalizada(
    State(state): State<AppState>,
    Path((tabela, id)): Path<(String, i64)>,
    headers: HeaderMap,
    autor: Autor,
) -> Result<StatusCode, AppError> {
    tabela_valida(&tabela)?;
    let sql = "DELETE FROM panorama_colunas_personalizadas WHERE tabela = $1 AND id = $2 RETURNING id, nome, formula, formato";
    let apagada: Option<Personalizada> = sqlx::query_as(sql).bind(&tabela).bind(id).fetch_optional(state.db()?).await?;
    if let Some(p) = apagada {
        state.hub.dados_mudaram("colunas", origem(&headers));
        registrar_personalizada(&state, &autor, &tabela, Some(&p), None).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

// ---- Simulações ------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
struct Simulacao {
    id: i64,
    cod_produto: i64,
    quantidade: f64,
}

#[derive(Deserialize)]
struct NovaSimulacao {
    cod_produto: i64,
    quantidade: f64,
}

/// GET /api/panorama/simulacoes — na ordem em que foram criadas (é a ordem em
/// que usam o estoque).
async fn listar_simulacoes(State(state): State<AppState>) -> Result<Json<Vec<Simulacao>>, AppError> {
    let lista = sqlx::query_as("SELECT id, cod_produto, quantidade FROM panorama_simulacoes ORDER BY id")
        .fetch_all(state.db()?)
        .await?;
    Ok(Json(lista))
}

/// POST /api/panorama/simulacoes — corpo `{"cod_produto": 1, "quantidade": 10}`.
async fn criar_simulacao(
    State(state): State<AppState>,
    headers: HeaderMap,
    autor: Autor,
    Json(nova): Json<NovaSimulacao>,
) -> Result<(StatusCode, Json<Simulacao>), AppError> {
    if !(nova.quantidade.is_finite() && nova.quantidade > 0.0) {
        return Err(AppError::BadRequest("A quantidade deve ser maior que zero.".into()));
    }
    let s: Simulacao = sqlx::query_as(
        "INSERT INTO panorama_simulacoes (cod_produto, quantidade) VALUES ($1, $2)
         RETURNING id, cod_produto, quantidade",
    )
    .bind(nova.cod_produto)
    .bind(nova.quantidade)
    .fetch_one(state.db()?)
    .await?;
    state.hub.dados_mudaram("simulacoes", origem(&headers));
    let detalhe = json!({ "id": s.id, "cod_produto": s.cod_produto, "quantidade": s.quantidade });
    registrar(&state, &autor, "simulacao_criada", detalhe).await;
    Ok((StatusCode::CREATED, Json(s)))
}

/// DELETE /api/panorama/simulacoes/{id}
async fn excluir_simulacao(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    autor: Autor,
) -> Result<StatusCode, AppError> {
    let apagada: Option<Simulacao> = sqlx::query_as(
        "DELETE FROM panorama_simulacoes WHERE id = $1 RETURNING id, cod_produto, quantidade",
    )
    .bind(id)
    .fetch_optional(state.db()?)
    .await?;
    if let Some(s) = apagada {
        state.hub.dados_mudaram("simulacoes", origem(&headers));
        let detalhe = json!({ "id": s.id, "cod_produto": s.cod_produto, "quantidade": s.quantidade });
        registrar(&state, &autor, "simulacao_excluida", detalhe).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

// ---- Realizado parcial -------------------------------------------------------

/// Um tipo de volume: quantos volumes e quantas peças vão em cada um.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Grupo {
    volumes: f64,
    qtd_volume: f64,
}

#[derive(Serialize, Deserialize, sqlx::FromRow)]
struct Lancamento {
    op: i64,
    /// Posição do item na OP (0 = primeiro).
    linha: i32,
    cod_produto: i64,
    /// Total realizado da linha. Com `grupos`, o servidor recalcula: soma de volumes × qtd_volume.
    realizado: f64,
    /// Só quando há um tipo de volume (e nos lançamentos antigos).
    #[serde(default)]
    volumes: Option<f64>,
    #[serde(default)]
    qtd_volume: Option<f64>,
    #[serde(default)]
    grupos: Option<SqlJson<Vec<Grupo>>>,
}

/// Uma confirmação de realizado: o total novo e o de antes (0 = apagado / não havia).
#[derive(Serialize, sqlx::FromRow)]
struct Confirmacao {
    id: i64,
    op: i64,
    linha: i32,
    cod_produto: i64,
    em: DateTime<Utc>,
    volumes: Option<f64>,
    qtd_volume: Option<f64>,
    grupos: Option<SqlJson<Vec<Grupo>>>,
    realizado: f64,
    anterior: f64,
    usuario: Option<String>,
    maquina: Option<String>,
}

/// GET /api/panorama/parciais
async fn listar_parciais(State(state): State<AppState>) -> Result<Json<Vec<Lancamento>>, AppError> {
    let lista = sqlx::query_as(
        "SELECT op, linha, cod_produto, realizado, volumes, qtd_volume, grupos FROM panorama_parciais ORDER BY op, linha",
    )
    .fetch_all(state.db()?)
    .await?;
    Ok(Json(lista))
}

#[derive(Deserialize)]
struct FiltroOp {
    op: i64,
}

/// GET /api/panorama/parciais/lancamentos?op= — confirmações das linhas da OP, da mais antiga para a mais nova.
async fn listar_confirmacoes(
    State(state): State<AppState>,
    Query(f): Query<FiltroOp>,
) -> Result<Json<Vec<Confirmacao>>, AppError> {
    let lista = sqlx::query_as(
        "SELECT id, op, linha, cod_produto, em, volumes, qtd_volume, grupos, realizado, anterior, usuario, maquina
         FROM panorama_parciais_lancamentos WHERE op = $1 ORDER BY id",
    )
    .bind(f.op)
    .fetch_all(state.db()?)
    .await?;
    Ok(Json(lista))
}

/// Guarda a confirmação (para mostrar os deltas) e registra no histórico geral.
async fn registrar_parcial(state: &AppState, autor: &Autor, l: &Lancamento, anterior: f64) {
    if let Ok(db) = state.db() {
        let r = sqlx::query(
            "INSERT INTO panorama_parciais_lancamentos
                (op, linha, cod_produto, volumes, qtd_volume, grupos, realizado, anterior, usuario, maquina)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(l.op)
        .bind(l.linha)
        .bind(l.cod_produto)
        .bind(l.volumes)
        .bind(l.qtd_volume)
        .bind(&l.grupos)
        .bind(l.realizado)
        .bind(anterior)
        .bind(&autor.usuario)
        .bind(&autor.maquina)
        .execute(db)
        .await;
        if let Err(e) = r {
            tracing::error!("Não consegui guardar a confirmação do realizado da OP {}: {e}", l.op);
        }
    }
    let detalhe = json!({
        "op": l.op,
        "linha": l.linha,
        "cod_produto": l.cod_produto,
        "anterior": (anterior > 0.0).then_some(anterior),
        "realizado": (l.realizado > 0.0).then_some(l.realizado),
        "volumes": l.volumes,
        "qtd_volume": l.qtd_volume,
        "grupos": l.grupos.as_ref().map(|g| &g.0),
    });
    registrar(state, autor, "parcial", detalhe).await;
}

/// Confere os tipos de volume, tira os de zero volumes e acerta o total.
fn normalizar(l: &mut Lancamento) -> Result<(), AppError> {
    let Some(SqlJson(grupos)) = &mut l.grupos else { return Ok(()) };
    let valido = |g: &Grupo| g.volumes.is_finite() && g.volumes >= 0.0 && g.qtd_volume.is_finite() && g.qtd_volume > 0.0;
    if !grupos.iter().all(valido) {
        return Err(AppError::BadRequest(
            "Em cada tipo de volume, volumes deve ser zero ou mais e a quantidade por volume, maior que zero.".into(),
        ));
    }
    grupos.retain(|g| g.volumes > 0.0);
    l.realizado = grupos.iter().map(|g| g.volumes * g.qtd_volume).sum();
    (l.volumes, l.qtd_volume) = match grupos.as_slice() {
        [g] => (Some(g.volumes), Some(g.qtd_volume)),
        _ => (None, None),
    };
    Ok(())
}

/// PUT /api/panorama/parciais — corpo `{"op", "linha", "cod_produto", "realizado", "grupos"?: [{"volumes", "qtd_volume"}]}`.
/// O realizado é sempre o total da linha (com `grupos`, a soma deles).
async fn gravar_parcial(
    State(state): State<AppState>,
    headers: HeaderMap,
    autor: Autor,
    Json(mut l): Json<Lancamento>,
) -> Result<StatusCode, AppError> {
    normalizar(&mut l)?;
    if !(l.realizado.is_finite() && l.realizado > 0.0) || l.linha < 0 {
        return Err(AppError::BadRequest("O realizado deve ser maior que zero (para apagar, use DELETE).".into()));
    }
    if l.volumes.is_some_and(|v| !(v.is_finite() && v >= 0.0)) || l.qtd_volume.is_some_and(|q| !(q.is_finite() && q > 0.0)) {
        return Err(AppError::BadRequest("Volumes deve ser zero ou mais e a quantidade por volume, maior que zero.".into()));
    }
    type Salvo = (f64, Option<f64>, Option<f64>, Option<SqlJson<Vec<Grupo>>>);
    let anterior: Option<Salvo> = sqlx::query_as(
        "SELECT realizado, volumes, qtd_volume, grupos FROM panorama_parciais
         WHERE op = $1 AND linha = $2 AND cod_produto = $3",
    )
    .bind(l.op)
    .bind(l.linha)
    .bind(l.cod_produto)
    .fetch_optional(state.db()?)
    .await?;
    sqlx::query(
        "INSERT INTO panorama_parciais (op, linha, cod_produto, realizado, volumes, qtd_volume, grupos)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (op, linha, cod_produto) DO UPDATE SET realizado = EXCLUDED.realizado,
             volumes = EXCLUDED.volumes, qtd_volume = EXCLUDED.qtd_volume, grupos = EXCLUDED.grupos,
             atualizado_em = now()",
    )
    .bind(l.op)
    .bind(l.linha)
    .bind(l.cod_produto)
    .bind(l.realizado)
    .bind(l.volumes)
    .bind(l.qtd_volume)
    .bind(&l.grupos)
    .execute(state.db()?)
    .await?;
    state.hub.dados_mudaram("parciais", origem(&headers));
    let grupos_novos = l.grupos.as_ref().map(|g| &g.0);
    let mudou = anterior
        .as_ref()
        .is_none_or(|(r, v, q, g)| (*r, *v, *q, g.as_ref().map(|g| &g.0)) != (l.realizado, l.volumes, l.qtd_volume, grupos_novos));
    if mudou {
        registrar_parcial(&state, &autor, &l, anterior.map_or(0.0, |a| a.0)).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// DELETE /api/panorama/parciais/{op}/{linha}/{cod_produto}
async fn excluir_parcial(
    State(state): State<AppState>,
    Path((op, linha, cod_produto)): Path<(i64, i32, i64)>,
    headers: HeaderMap,
    autor: Autor,
) -> Result<StatusCode, AppError> {
    let apagado: Option<f64> = sqlx::query_scalar(
        "DELETE FROM panorama_parciais WHERE op = $1 AND linha = $2 AND cod_produto = $3 RETURNING realizado",
    )
    .bind(op)
    .bind(linha)
    .bind(cod_produto)
    .fetch_optional(state.db()?)
    .await?;
    if let Some(anterior) = apagado {
        state.hub.dados_mudaram("parciais", origem(&headers));
        let zerado = Lancamento {
            op,
            linha,
            cod_produto,
            realizado: 0.0,
            volumes: None,
            qtd_volume: None,
            grupos: Some(SqlJson(Vec::new())),
        };
        registrar_parcial(&state, &autor, &zerado, anterior).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lanc(grupos: Vec<(f64, f64)>) -> Lancamento {
        Lancamento {
            op: 1,
            linha: 0,
            cod_produto: 5,
            realizado: 999.0,
            volumes: None,
            qtd_volume: None,
            grupos: Some(SqlJson(grupos.into_iter().map(|(volumes, qtd_volume)| Grupo { volumes, qtd_volume }).collect())),
        }
    }

    #[test]
    fn personalizadas_de_todos_entram_na_disposicao_de_cada_um() {
        let p = Personalizada {
            id: 7,
            nome: "Necessidade".into(),
            formula: SqlJson(vec![json!({"Coluna": "Estoque"})]),
            formato: "Quantidade".into(),
        };
        // A disposição guardada (ordem e visibilidade) fica; a lista guardada antes é trocada.
        let propria = json!({"colunas": [["Material", true]], "personalizadas": [{"id": 1}]});
        let c = com_personalizadas(Some(propria), std::slice::from_ref(&p));
        assert_eq!(c["colunas"], json!([["Material", true]]));
        assert_eq!(c["personalizadas"], json!([{"id": 7, "nome": "Necessidade", "formula": [{"Coluna": "Estoque"}], "formato": "Quantidade"}]));
        // Quem nunca configurou recebe só as personalizadas; sem nada, null.
        assert_eq!(com_personalizadas(None, std::slice::from_ref(&p)).get("colunas"), None);
        assert_eq!(com_personalizadas(None, &[]), Value::Null);
        assert_eq!(com_personalizadas(Some(json!({"colunas": [], "personalizadas": []})), &[]), json!({"colunas": []}));
        // Sem id no corpo (vem do caminho) e formato padrão.
        let corpo: Personalizada = serde_json::from_value(json!({"nome": "X", "formula": []})).unwrap();
        assert_eq!((corpo.id, corpo.formato.as_str()), (0, "Quantidade"));
    }

    #[test]
    fn total_e_a_soma_dos_tipos_de_volume() {
        let mut l = lanc(vec![(1.0, 2000.0), (3.0, 1000.0), (0.0, 500.0)]);
        normalizar(&mut l).unwrap();
        assert_eq!(l.realizado, 5000.0, "o total enviado é ignorado");
        assert_eq!(l.grupos.as_ref().unwrap().0.len(), 2, "tipo com zero volumes sai");
        assert_eq!((l.volumes, l.qtd_volume), (None, None));

        let mut um = lanc(vec![(8.0, 500.0)]);
        normalizar(&mut um).unwrap();
        assert_eq!((um.realizado, um.volumes, um.qtd_volume), (4000.0, Some(8.0), Some(500.0)));

        assert!(normalizar(&mut lanc(vec![(1.0, 0.0)])).is_err());
        assert!(normalizar(&mut lanc(vec![(-1.0, 10.0)])).is_err());
    }
}
