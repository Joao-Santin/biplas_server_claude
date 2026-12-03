-- Pedidos de venda do eGestor na situação "Venda" (50 = concluído), com o
-- detalhe completo (itens e quantidades), para o consumo por período do Panorama.
-- Diferente de `egestor_vendas`, aqui fica o histórico: o detalhe de cada PV
-- só é lido de novo quando a linha dele na listagem do eGestor muda (`resumo`).
-- Os que deixam de ser venda concluída (voltaram a orçamento, excluídos,
-- inativos ou arquivados/cancelados) saem.
-- `dados` é o JSON exatamente como o eGestor devolve em /v1/vendas/{codigo}.
CREATE TABLE egestor_vendas_concluidas (
    codigo        BIGINT      PRIMARY KEY,
    -- A linha do PV na listagem /v1/vendas quando o detalhe foi lido.
    resumo        JSONB       NOT NULL,
    dados         JSONB       NOT NULL,
    atualizado_em TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX egestor_vendas_concluidas_dt_idx ON egestor_vendas_concluidas ((dados ->> 'dtVenda'));
