-- Perfis de visualização do Panorama de Injetados: filtros e colunas salvos
-- com um nome, nas abas Necessidades e Produtos. Cada perfil é da conta que o
-- criou (só ela vê e usa); apagar a conta apaga os perfis dela.
CREATE TABLE panorama_perfis (
    id            BIGSERIAL   PRIMARY KEY,
    usuario_id    BIGINT      NOT NULL REFERENCES panorama_usuarios (id) ON DELETE CASCADE,
    tabela        TEXT        NOT NULL CHECK (tabela IN ('necessidades', 'produtos')),
    nome          TEXT        NOT NULL,
    -- Como o programa guarda: {"colunas": {...}, "filtro": {...}, ...}.
    config        JSONB       NOT NULL,
    criado_em     TIMESTAMPTZ NOT NULL DEFAULT now(),
    atualizado_em TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- "Compras" e "compras" são o mesmo perfil da mesma conta e tabela.
CREATE UNIQUE INDEX panorama_perfis_nome_idx ON panorama_perfis (usuario_id, tabela, lower(nome));
