-- Pedidos de venda do eGestor na situação "Orçamento" (10), com o detalhe
-- completo (itens e quantidades). A sincronização deixa aqui só os que estão
-- em orçamento agora: os que viraram venda ou foram excluídos saem.
-- `dados` é o JSON exatamente como o eGestor devolve em /v1/vendas/{codigo}.
CREATE TABLE egestor_vendas (
    codigo        BIGINT      PRIMARY KEY,
    dados         JSONB       NOT NULL,
    atualizado_em TIMESTAMPTZ NOT NULL DEFAULT now()
);
