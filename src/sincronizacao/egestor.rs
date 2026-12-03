//! Sincronização do eGestor: OPs em aberto (com o detalhe de cada uma),
//! pedidos de venda em orçamento e concluídos (com os itens),
//! cadastro de produtos, composições e categorias.
//!
//! Tudo é lido primeiro e gravado no fim, numa transação só: quem lê o banco
//! nunca vê metade de uma sincronização.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    time::{Duration, Instant},
};

use reqwest::Method;
use serde_json::{Value, json};
use sqlx::PgConnection;

use super::EGESTOR;
use crate::{egestor::EgestorClient, error::AppError, state::AppState};

/// Situação "em aberto" das OPs no eGestor.
pub const SITUACAO_ABERTA: i64 = 10;
/// Situação "Orçamento" dos pedidos de venda.
const SITUACAO_ORCAMENTO: i64 = 10;
/// Situação "Venda" (pedido concluído).
const SITUACAO_VENDA: i64 = 50;
/// O eGestor limita a 60 requisições por minuto.
const INTERVALO_MIN: Duration = Duration::from_millis(1050);
const MAX_TENTATIVAS: u32 = 6;

/// Faz as chamadas respeitando o limite do eGestor e repetindo em caso de
/// 429, erro 5xx ou falha de rede.
struct Coletor<'a> {
    api: &'a EgestorClient,
    ultima: Option<Instant>,
}

impl Coletor<'_> {
    async fn chamar(&mut self, method: Method, caminho: &str, corpo: Option<&Value>) -> Result<(u16, Value), AppError> {
        let mut tentativa = 0;
        loop {
            tentativa += 1;
            if let Some(t) = self.ultima {
                let passou = t.elapsed();
                if passou < INTERVALO_MIN {
                    tokio::time::sleep(INTERVALO_MIN - passou).await;
                }
            }
            self.ultima = Some(Instant::now());

            match self.api.json(method.clone(), caminho, corpo).await {
                Err(AppError::Upstream { erro, .. }) if tentativa < MAX_TENTATIVAS => {
                    tracing::warn!("eGestor: erro de rede em {caminho} ({erro}); tentando de novo...");
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
                Ok((status, _)) if (status == 429 || status >= 500) && tentativa < MAX_TENTATIVAS => {
                    let espera = 10 * u64::from(tentativa);
                    tracing::warn!("eGestor: {status} em {caminho}; aguardando {espera}s...");
                    tokio::time::sleep(Duration::from_secs(espera)).await;
                }
                outro => return outro,
            }
        }
    }

    async fn sucesso(&mut self, method: Method, caminho: &str, corpo: Option<&Value>) -> Result<Value, AppError> {
        let (status, v) = self.chamar(method, caminho, corpo).await?;
        if !(200..300).contains(&status) {
            return Err(AppError::Egestor { status, body: format!("{caminho}: {v}") });
        }
        Ok(v)
    }

    async fn get(&mut self, caminho: &str) -> Result<Value, AppError> {
        self.sucesso(Method::GET, caminho, None).await
    }

    /// Lê todas as páginas de uma listagem (`data`, `last_page`).
    ///
    /// O `last_page` do eGestor conta registros excluídos, então uma página
    /// pode vir com menos itens (ou vazia): vamos até o maior `last_page`
    /// visto, sem parar em página vazia, e tiramos duplicados por `codigo`.
    async fn todas_paginas(
        &mut self,
        caminho: &str,
        mut progresso: impl FnMut(u64, u64, usize),
    ) -> Result<Vec<Value>, AppError> {
        let sep = if caminho.contains('?') { '&' } else { '?' };
        let mut itens = Vec::new();
        let mut vistos = HashSet::new();
        let (mut pagina, mut ultima) = (1u64, 1u64);
        loop {
            let v = self.get(&format!("{caminho}{sep}page={pagina}")).await?;
            ultima = ultima.max(v["last_page"].as_u64().unwrap_or(pagina));
            for item in v["data"].as_array().into_iter().flatten() {
                if item["codigo"].as_i64().is_none_or(|c| vistos.insert(c)) {
                    itens.push(item.clone());
                }
            }
            progresso(pagina, ultima, itens.len());
            if pagina >= ultima {
                return Ok(itens);
            }
            pagina += 1;
        }
    }
}

/// Os relatórios do eGestor devolvem até os códigos como texto.
fn inteiro(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str()?.trim().parse().ok())
}

/// O relatório pode trazer o mesmo produto em várias linhas, cada uma com
/// parte dos insumos: junta tudo numa linha por produto.
fn agrupar_composicoes(linhas: Vec<Value>) -> BTreeMap<i64, Value> {
    let mut mapa: BTreeMap<i64, Value> = BTreeMap::new();
    for linha in linhas {
        let Some(cod) = inteiro(&linha["cod"]) else { continue };
        let insumos = linha["insumos"].as_array().cloned().unwrap_or_default();
        match mapa.get_mut(&cod) {
            Some(existente) => {
                if let Some(lista) = existente["insumos"].as_array_mut() {
                    lista.extend(insumos);
                }
            }
            None => {
                let mut linha = linha;
                linha["insumos"] = Value::Array(insumos);
                mapa.insert(cod, linha);
            }
        }
    }
    mapa
}

/// Por código, sem repetir (o último vence).
fn por_codigo(itens: impl IntoIterator<Item = Value>) -> BTreeMap<i64, Value> {
    itens.into_iter().filter_map(|v| Some((v["codigo"].as_i64()?, v))).collect()
}

/// Troca o `estoque` de cada produto pelo do relatório "estoque do dia", que
/// tem as casas decimais. Produto fora do relatório fica com o do cadastro.
fn aplicar_estoque_do_dia(produtos: &mut BTreeMap<i64, Value>, linhas: &[Value]) {
    for linha in linhas {
        let Some(cod) = inteiro(&linha["codigo"]) else { continue };
        let e = &linha["estoque"];
        let Some(estoque) = e.as_f64().or_else(|| e.as_str()?.trim().parse().ok()) else { continue };
        if let Some(p) = produtos.get_mut(&cod) {
            p["estoque"] = json!(estoque);
        }
    }
}

/// Produtos e insumos citados nas OPs.
fn citados_nas_ops(ops: &[Value]) -> Vec<i64> {
    let mut codigos: Vec<i64> = ops
        .iter()
        .flat_map(|o| o["produtos"].as_array().into_iter().flatten())
        .flat_map(|p| {
            let insumos = p["insumos"].as_array().into_iter().flatten().filter_map(|i| i["codInsumo"].as_i64());
            p["codProduto"].as_i64().into_iter().chain(insumos)
        })
        .collect();
    codigos.sort_unstable();
    codigos.dedup();
    codigos
}

/// Na listagem, `ativo` vem como booleano (vendas) ou 0/1 (OPs).
fn ativo(v: &Value) -> bool {
    !matches!(&v["ativo"], Value::Bool(false)) && v["ativo"].as_i64() != Some(0)
}

/// Orçamento com a tag "arquivado" (sem diferenciar maiúsculas) virou só
/// arquivo: não conta como venda em aberto.
fn arquivado(v: &Value) -> bool {
    v["tags"].as_array().into_iter().flatten().filter_map(Value::as_str).any(|t| t.trim().eq_ignore_ascii_case("arquivado"))
}

/// Pedido de venda que conta: em orçamento, ativo e não arquivado.
fn orcamento_valido(v: &Value) -> bool {
    inteiro(&v["situacao"]) == Some(SITUACAO_ORCAMENTO) && ativo(v) && !arquivado(v)
}

/// Tem a tag "cancelado" (sem diferenciar maiúsculas).
fn cancelado(v: &Value) -> bool {
    v["tags"].as_array().into_iter().flatten().filter_map(Value::as_str).any(|t| t.trim().eq_ignore_ascii_case("cancelado"))
}

/// Venda concluída que conta para o consumo: situação "Venda", ativa, não arquivada nem cancelada.
fn venda_concluida(v: &Value) -> bool {
    inteiro(&v["situacao"]) == Some(SITUACAO_VENDA) && ativo(v) && !arquivado(v) && !cancelado(v)
}

/// Vendas concluídas da listagem, por código, com a linha da listagem de cada uma.
fn concluidas_da_lista(lista: &[Value]) -> BTreeMap<i64, Value> {
    por_codigo(lista.iter().filter(|v| venda_concluida(v)).cloned())
}

/// Códigos cujo detalhe precisa ser lido: os que não estão guardados ou cuja
/// linha na listagem mudou desde a última leitura.
fn concluidas_a_ler(lista: &BTreeMap<i64, Value>, guardadas: &HashMap<i64, Value>) -> Vec<i64> {
    lista.iter().filter(|(cod, resumo)| guardadas.get(cod) != Some(resumo)).map(|(cod, _)| *cod).collect()
}

/// Códigos dos pedidos de venda que contam (`orcamento_valido`). O eGestor ignora
/// o filtro `situacao` da listagem de vendas: o filtro é feito aqui.
fn orcamentos_da_lista(lista: &[Value]) -> Vec<i64> {
    let mut codigos: Vec<i64> = lista
        .iter()
        .filter(|v| orcamento_valido(v))
        .filter_map(|v| v["codigo"].as_i64())
        .collect();
    codigos.sort_unstable();
    codigos.dedup();
    codigos
}

/// Pedidos de venda em orçamento da listagem, com os itens (`de`..`ate` da barra de progresso).
async fn ler_orcamentos(
    c: &mut Coletor<'_>,
    lista: &[Value],
    prog: &impl Fn(String, f32),
    de: f32,
    ate: f32,
) -> Result<Vec<Value>, AppError> {
    let codigos = orcamentos_da_lista(lista);
    let total = codigos.len().max(1);
    let mut vendas = Vec::with_capacity(codigos.len());
    for (i, cod) in codigos.iter().enumerate() {
        prog(format!("Lendo orçamento {cod} ({}/{})", i + 1, codigos.len()), de + (ate - de) * i as f32 / total as f32);
        match c.chamar(Method::GET, &format!("/v1/vendas/{cod}"), None).await? {
            // Pode ter virado venda, sido arquivado ou excluído entre a listagem e o detalhe.
            (200..=299, v) if orcamento_valido(&v) => vendas.push(v),
            (200..=299 | 404 | 410, _) => {}
            (status, v) => return Err(AppError::Egestor { status, body: format!("/v1/vendas/{cod}: {v}") }),
        }
    }
    Ok(vendas)
}

/// Vendas concluídas lidas nesta sincronização.
struct Concluidas {
    /// Todas as vendas concluídas da listagem (as outras saem do banco).
    validas: Vec<i64>,
    /// Detalhes lidos agora: (código, linha da listagem, detalhe).
    lidas: Vec<(i64, Value, Value)>,
    /// Ficaram para a próxima sincronização (o eGestor falhou no meio).
    faltaram: usize,
}

/// Lê o detalhe só das vendas concluídas novas ou alteradas. Se o eGestor falhar
/// no meio, fica o que já foi lido e o resto vem na próxima sincronização.
async fn ler_concluidas(
    c: &mut Coletor<'_>,
    db: &sqlx::PgPool,
    lista: &[Value],
    prog: &impl Fn(String, f32),
    de: f32,
    ate: f32,
) -> Result<Concluidas, AppError> {
    let na_lista = concluidas_da_lista(lista);
    let guardadas: HashMap<i64, Value> =
        sqlx::query_as::<_, (i64, Value)>("SELECT codigo, resumo FROM egestor_vendas_concluidas")
            .fetch_all(db)
            .await?
            .into_iter()
            .collect();
    let a_ler = concluidas_a_ler(&na_lista, &guardadas);
    let total = a_ler.len().max(1);
    let mut r = Concluidas { validas: na_lista.keys().copied().collect(), lidas: Vec::new(), faltaram: 0 };
    for (i, cod) in a_ler.iter().enumerate() {
        prog(format!("Lendo venda concluída {cod} ({}/{})", i + 1, a_ler.len()), de + (ate - de) * i as f32 / total as f32);
        match c.chamar(Method::GET, &format!("/v1/vendas/{cod}"), None).await {
            Ok((200..=299, v)) if venda_concluida(&v) => r.lidas.push((*cod, na_lista[cod].clone(), v)),
            // Mudou entre a listagem e o detalhe: na próxima sincronização se resolve.
            Ok((200..=299 | 404 | 410, _)) => r.validas.retain(|c| c != cod),
            Ok((status, v)) => {
                tracing::warn!("eGestor: /v1/vendas/{cod} → {status}: {v}; o resto das vendas concluídas fica para a próxima");
                r.faltaram = a_ler.len() - i;
                break;
            }
            Err(e) => {
                tracing::warn!("eGestor: {e}; o resto das vendas concluídas fica para a próxima");
                r.faltaram = a_ler.len() - i;
                break;
            }
        }
    }
    Ok(r)
}

pub async fn sincronizar(state: &AppState) -> Result<Value, AppError> {
    let db = state.db()?;
    let mut c = Coletor { api: state.egestor()?, ultima: None };
    let prog = |etapa: String, fracao: f32| state.hub.progresso(EGESTOR, etapa, fracao);

    // Chamadas rápidas primeiro.
    prog("Lendo composições cadastradas...".into(), 0.0);
    let filtros = json!({ "codProds": "", "categoria": "", "tags": "" });
    let Value::Array(linhas) = c.sucesso(Method::POST, "/v1/relatorios/composicoes", Some(&filtros)).await? else {
        return Err(AppError::Internal("O relatório de composições do eGestor não devolveu uma lista".into()));
    };
    let composicoes = agrupar_composicoes(linhas);
    prog("Lendo categorias...".into(), 0.01);
    let categorias = por_codigo(c.todas_paginas("/v1/categorias", |_, _, _| {}).await?);

    // Lista de OPs em aberto (2% – 5%).
    let lista = c
        .todas_paginas(&format!("/v1/producao?situacao={SITUACAO_ABERTA}"), |p, u, _| {
            prog(format!("Listando OPs em aberto (página {p}/{u})"), 0.02 + 0.03 * p as f32 / u as f32)
        })
        .await?;
    let mut abertas: Vec<i64> = lista
        .iter()
        .filter(|o| o["situacao"].as_i64() == Some(SITUACAO_ABERTA))
        .filter(|o| o["ativo"].as_i64().unwrap_or(1) == 1)
        .filter_map(|o| o["codigo"].as_i64())
        .collect();
    abertas.sort_unstable();
    abertas.dedup();

    // Detalhe de cada OP (5% – 40%).
    let mut ops = Vec::with_capacity(abertas.len());
    let total = abertas.len().max(1);
    for (i, cod) in abertas.iter().enumerate() {
        prog(
            format!("Lendo composição da OP {cod} ({}/{})", i + 1, abertas.len()),
            0.05 + 0.35 * i as f32 / total as f32,
        );
        ops.push(c.get(&format!("/v1/producao/{cod}")).await?);
    }

    // Cadastro de produtos (40% – 75%).
    let mut produtos = por_codigo(
        c.todas_paginas("/v1/produtos", |p, u, n| {
            prog(format!("Lendo cadastro de produtos (página {p}/{u}, {n} produtos)"), 0.40 + 0.35 * p as f32 / u as f32)
        })
        .await?,
    );

    // Pedidos de venda (75% – 93%): a listagem serve aos orçamentos e às vendas
    // concluídas. Se o eGestor falhar aqui, o resto da sincronização vale e ficam
    // os pedidos da sincronização anterior.
    let lista_vendas = c
        .todas_paginas("/v1/vendas", |p, u, _| {
            prog(format!("Listando pedidos de venda (página {p}/{u})"), 0.75 + 0.03 * p as f32 / u as f32)
        })
        .await
        .inspect_err(|e| tracing::warn!("eGestor: não consegui listar os pedidos de venda; ficam os anteriores: {e}"))
        .ok();
    let mut orcamentos = None;
    let mut concluidas = None;
    if let Some(lista) = &lista_vendas {
        orcamentos = match ler_orcamentos(&mut c, lista, &prog, 0.78, 0.84).await {
            Ok(v) => Some(v),
            Err(e) => {
                tracing::warn!("eGestor: não consegui ler os orçamentos de venda; ficam os anteriores: {e}");
                None
            }
        };
        concluidas = match ler_concluidas(&mut c, db, lista, &prog, 0.84, 0.93).await {
            Ok(v) => Some(v),
            Err(e) => {
                tracing::warn!("eGestor: não consegui ler as vendas concluídas; ficam as anteriores: {e}");
                None
            }
        };
    }

    // Produtos das OPs que a listagem não trouxe (ex.: inativos) (93% – 95%).
    let faltantes: Vec<i64> = citados_nas_ops(&ops).into_iter().filter(|c| !produtos.contains_key(c)).collect();
    for cod in faltantes {
        prog(format!("Buscando produto {cod}"), 0.94);
        if let Ok(v) = c.get(&format!("/v1/produtos/{cod}")).await {
            produtos.insert(cod, v);
        }
    }

    // O cadastro de produtos traz o estoque truncado (516,9 vem como 516); o
    // relatório "estoque do dia" traz o valor com as casas decimais (95%).
    prog("Lendo estoque do dia...".into(), 0.95);
    let filtros = json!({
        "dia": chrono::Local::now().format("%Y-%m-%d").to_string(),
        "categoria": "",
        "tags": "",
        "semExcluidos": false,
        "semEstNaoControl": false,
        "mostrarEstoqueNegativo": true,
        "mostrarCodProprio": false,
        "apresentarArquivados": true,
    });
    let Value::Array(linhas) = c.sucesso(Method::POST, "/v1/relatorios/estoqueDoDia", Some(&filtros)).await? else {
        return Err(AppError::Internal("O relatório de estoque do dia do eGestor não devolveu uma lista".into()));
    };
    aplicar_estoque_do_dia(&mut produtos, &linhas);

    // OPs que estavam em aberto e saíram da lista: guarda como ficaram (95% – 98%).
    let sairam: Vec<i64> = sqlx::query_scalar("SELECT codigo FROM egestor_producao WHERE aberta AND NOT (codigo = ANY($1))")
        .bind(&abertas)
        .fetch_all(db)
        .await?;
    let mut fechadas = Vec::new();
    let mut sumiram = Vec::new();
    for cod in &sairam {
        prog(format!("Atualizando OP {cod}, que saiu das abertas"), 0.96);
        match c.chamar(Method::GET, &format!("/v1/producao/{cod}"), None).await {
            Ok((200..=299, v)) => fechadas.push((*cod, v)),
            Ok((404 | 410, _)) => sumiram.push(*cod),
            // Sem o detalhe novo, fica o antigo, só marcada como fechada.
            _ => {}
        }
    }

    prog("Gravando no banco...".into(), 0.98);
    let num_composicoes = composicoes.len();
    let mut tx = db.begin().await?;
    substituir(&mut tx, "egestor_composicoes", "cod_produto", composicoes.into_iter().collect()).await?;
    substituir(&mut tx, "egestor_categorias", "codigo", categorias.iter().map(|(k, v)| (*k, v.clone())).collect()).await?;
    substituir(&mut tx, "egestor_produtos", "codigo", produtos.iter().map(|(k, v)| (*k, v.clone())).collect()).await?;
    if let Some(v) = &orcamentos {
        substituir(&mut tx, "egestor_vendas", "codigo", por_codigo(v.iter().cloned()).into_iter().collect()).await?;
    }
    if let Some(v) = &concluidas {
        gravar_concluidas(&mut tx, v).await?;
    }
    gravar_ops(&mut tx, &ops, true).await?;
    gravar_ops(&mut tx, &fechadas.iter().map(|(_, v)| v.clone()).collect::<Vec<_>>(), false).await?;
    sqlx::query("UPDATE egestor_producao SET aberta = FALSE, atualizado_em = now() WHERE aberta AND NOT (codigo = ANY($1))")
        .bind(&abertas)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM egestor_producao WHERE codigo = ANY($1)").bind(&sumiram).execute(&mut *tx).await?;
    let descartados = descartar_parciais_invalidos(&mut tx).await?;
    tx.commit().await?;

    if descartados > 0 {
        state.hub.dados_mudaram("parciais", None);
    }
    Ok(json!({
        "ops_abertas": ops.len(),
        "ops_fechadas": sairam.len(),
        "produtos": produtos.len(),
        "composicoes": num_composicoes,
        "categorias": categorias.len(),
        // `null` = não deu para ler nesta sincronização (ficaram os anteriores).
        "orcamentos": orcamentos.as_ref().map(Vec::len),
        "vendas_concluidas": concluidas.as_ref().map(|v| v.validas.len()),
        "vendas_concluidas_lidas": concluidas.as_ref().map(|v| v.lidas.len()),
        "vendas_concluidas_pendentes": concluidas.as_ref().map(|v| v.faltaram),
        "parciais_descartados": descartados,
    }))
}


/// Deixa a tabela com exatamente estes registros. `atualizado_em` só muda
/// quando o conteúdo mudou.
async fn substituir(tx: &mut PgConnection, tabela: &str, chave: &str, itens: Vec<(i64, Value)>) -> Result<(), sqlx::Error> {
    let (codigos, dados): (Vec<i64>, Vec<Value>) = itens.into_iter().unzip();
    sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {tabela} WHERE NOT ({chave} = ANY($1))")))
        .bind(&codigos)
        .execute(&mut *tx)
        .await?;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO {tabela} ({chave}, dados)
         SELECT * FROM UNNEST($1::bigint[], $2::jsonb[])
         ON CONFLICT ({chave}) DO UPDATE SET dados = EXCLUDED.dados, atualizado_em = now()
         WHERE {tabela}.dados IS DISTINCT FROM EXCLUDED.dados"
    )))
    .bind(&codigos)
    .bind(&dados)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// Grava os detalhes lidos e tira as que deixaram de ser venda concluída.
async fn gravar_concluidas(tx: &mut PgConnection, v: &Concluidas) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM egestor_vendas_concluidas WHERE NOT (codigo = ANY($1))")
        .bind(&v.validas)
        .execute(&mut *tx)
        .await?;
    let codigos: Vec<i64> = v.lidas.iter().map(|(c, _, _)| *c).collect();
    let resumos: Vec<Value> = v.lidas.iter().map(|(_, r, _)| r.clone()).collect();
    let dados: Vec<Value> = v.lidas.iter().map(|(_, _, d)| d.clone()).collect();
    sqlx::query(
        "INSERT INTO egestor_vendas_concluidas (codigo, resumo, dados)
         SELECT * FROM UNNEST($1::bigint[], $2::jsonb[], $3::jsonb[])
         ON CONFLICT (codigo) DO UPDATE SET resumo = EXCLUDED.resumo, dados = EXCLUDED.dados, atualizado_em = now()",
    )
    .bind(&codigos)
    .bind(&resumos)
    .bind(&dados)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

async fn gravar_ops(tx: &mut PgConnection, ops: &[Value], aberta: bool) -> Result<(), sqlx::Error> {
    let porcod = por_codigo(ops.iter().cloned());
    let codigos: Vec<i64> = porcod.keys().copied().collect();
    let situacoes: Vec<Option<i64>> = porcod.values().map(|v| inteiro(&v["situacao"])).collect();
    let dados: Vec<Value> = porcod.into_values().collect();
    sqlx::query(
        "INSERT INTO egestor_producao (codigo, situacao, aberta, dados)
         SELECT c, s, $4, d FROM UNNEST($1::bigint[], $2::bigint[], $3::jsonb[]) AS t(c, s, d)
         ON CONFLICT (codigo) DO UPDATE
           SET situacao = EXCLUDED.situacao, aberta = EXCLUDED.aberta, dados = EXCLUDED.dados, atualizado_em = now()
         WHERE egestor_producao.dados IS DISTINCT FROM EXCLUDED.dados
            OR egestor_producao.aberta IS DISTINCT FROM EXCLUDED.aberta",
    )
    .bind(&codigos)
    .bind(&situacoes)
    .bind(&dados)
    .bind(aberta)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// O realizado parcial só vale enquanto a OP está aberta e a linha tem o
/// mesmo produto. Devolve quantos lançamentos foram apagados.
async fn descartar_parciais_invalidos(tx: &mut PgConnection) -> Result<u64, sqlx::Error> {
    let r = sqlx::query(
        "DELETE FROM panorama_parciais p
         WHERE NOT EXISTS (
            SELECT 1 FROM egestor_producao o
            WHERE o.codigo = p.op AND o.aberta
              AND o.dados -> 'produtos' -> p.linha ->> 'codProduto' = p.cod_produto::text
         )",
    )
    .execute(&mut *tx)
    .await?;
    Ok(r.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composicao_em_varias_linhas_vira_uma_so() {
        let mapa = agrupar_composicoes(vec![
            json!({"cod": "1004", "produto": "PORTA", "insumos": [{"codInsumo": "50"}]}),
            json!({"cod": "1004", "produto": "PORTA", "insumos": [{"codInsumo": "140"}]}),
            json!({"cod": 7, "produto": "SEM", "insumos": []}),
            json!({"cod": "x", "insumos": []}),
        ]);
        assert_eq!(mapa.len(), 2);
        assert_eq!(mapa[&1004]["insumos"], json!([{"codInsumo": "50"}, {"codInsumo": "140"}]));
        assert_eq!(mapa[&7]["produto"], "SEM");
    }

    #[test]
    fn so_orcamentos_ativos_da_listagem() {
        let lista = [
            json!({"codigo": 775, "situacao": 10, "ativo": true}),
            json!({"codigo": 22, "situacao": 50, "ativo": true}),
            json!({"codigo": 30, "situacao": "10", "ativo": false}),
            json!({"codigo": 12, "situacao": "10"}),
            json!({"codigo": 775, "situacao": 10, "ativo": true}),
            json!({"codigo": 40, "situacao": 10, "ativo": true, "tags": ["01-NEGOCIACAO", "ARQUIVADO"]}),
            json!({"codigo": 41, "situacao": 10, "ativo": true, "tags": [" arquivado "]}),
            json!({"codigo": 42, "situacao": 10, "ativo": true, "tags": ["ARQUIVADOS ANTIGOS"]}),
        ];
        assert_eq!(orcamentos_da_lista(&lista), [12, 42, 775]);
    }

    #[test]
    fn so_vendas_concluidas_validas() {
        let lista = [
            json!({"codigo": 1, "situacao": 50, "ativo": true}),
            json!({"codigo": 2, "situacao": 10, "ativo": true}),
            json!({"codigo": 3, "situacao": "50", "ativo": false}),
            json!({"codigo": 4, "situacao": 50, "tags": ["06-FATURADO"]}),
            json!({"codigo": 5, "situacao": 50, "tags": ["Cancelado"]}),
            json!({"codigo": 6, "situacao": 50, "tags": ["ARQUIVADO"]}),
        ];
        assert_eq!(concluidas_da_lista(&lista).keys().copied().collect::<Vec<_>>(), [1, 4]);
    }

    #[test]
    fn so_le_o_detalhe_das_vendas_novas_ou_alteradas() {
        let lista = concluidas_da_lista(&[
            json!({"codigo": 1, "situacao": 50, "valorTotal": 10}),
            json!({"codigo": 2, "situacao": 50, "valorTotal": 20}),
            json!({"codigo": 3, "situacao": 50, "valorTotal": 30}),
        ]);
        let guardadas: HashMap<i64, Value> = [
            (1, json!({"codigo": 1, "situacao": 50, "valorTotal": 10})),
            (2, json!({"codigo": 2, "situacao": 50, "valorTotal": 25})),
            (9, json!({"codigo": 9, "situacao": 50})),
        ]
        .into_iter()
        .collect();
        assert_eq!(concluidas_a_ler(&lista, &guardadas), [2, 3]);
    }

    #[test]
    fn produtos_e_insumos_citados_sem_repetir() {
        let ops = [
            json!({"produtos": [{"codProduto": 3, "insumos": [{"codInsumo": 9}, {"codInsumo": 1}]}]}),
            json!({"produtos": [{"codProduto": 1, "insumos": []}]}),
        ];
        assert_eq!(citados_nas_ops(&ops), [1, 3, 9]);
    }

    #[test]
    fn estoque_do_dia_traz_as_casas_decimais() {
        let mut produtos = por_codigo([
            json!({"codigo": 64, "estoque": 516}),
            json!({"codigo": 65, "estoque": 10}),
            json!({"codigo": 66, "estoque": 3}),
        ]);
        aplicar_estoque_do_dia(
            &mut produtos,
            &[
                json!({"codigo": 64, "estoque": 516.9}),
                json!({"codigo": "65", "estoque": "-2.125"}),
                json!({"codigo": 999, "estoque": 1}),
            ],
        );
        assert_eq!(produtos[&64]["estoque"], json!(516.9));
        assert_eq!(produtos[&65]["estoque"], json!(-2.125));
        assert_eq!(produtos[&66]["estoque"], json!(3));
        assert!(!produtos.contains_key(&999));
    }
}
