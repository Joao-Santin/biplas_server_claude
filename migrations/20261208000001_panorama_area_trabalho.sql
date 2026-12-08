-- Área de trabalho do Panorama de Injetados: as janelas que cada conta deixou
-- abertas (qual tela, posição, tamanho e ordem), para voltar como estava ao
-- abrir o programa de novo, em qualquer computador. Uma linha por conta;
-- apagar a conta apaga a área dela.
CREATE TABLE panorama_areas_trabalho (
    usuario_id    BIGINT      PRIMARY KEY REFERENCES panorama_usuarios (id) ON DELETE CASCADE,
    -- Como o programa guarda: {"janelas": [{"id", "tela", "x", "y", "largura", "altura", "maximizada"}, ...]}.
    config        JSONB       NOT NULL,
    atualizado_em TIMESTAMPTZ NOT NULL DEFAULT now()
);
