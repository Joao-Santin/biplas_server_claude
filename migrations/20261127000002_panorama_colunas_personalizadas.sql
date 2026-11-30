-- Colunas personalizadas do Panorama de Injetados (nome + fórmula) passam a ser
-- de todos os usuários. A posição e a visibilidade de cada uma continuam na
-- configuração de colunas de cada usuário (`panorama_colunas_usuario`).
CREATE TABLE panorama_colunas_personalizadas (
    tabela        TEXT        NOT NULL CHECK (tabela IN ('necessidades', 'produtos')),
    -- Número dado pelo programa ao criar (é o que a configuração de cada usuário guarda).
    id            BIGINT      NOT NULL,
    nome          TEXT        NOT NULL,
    -- Termos da fórmula, como o programa guarda: [{"Coluna": "Estoque"}, {"Operador": "Subtracao"}, ...].
    formula       JSONB       NOT NULL,
    formato       TEXT        NOT NULL DEFAULT 'Quantidade',
    criado_por    TEXT,
    criado_em     TIMESTAMPTZ NOT NULL DEFAULT now(),
    atualizado_em TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tabela, id)
);

-- "Necessidade" e "necessidade" são a mesma coluna.
CREATE UNIQUE INDEX panorama_colunas_personalizadas_nome_idx ON panorama_colunas_personalizadas (tabela, lower(nome));

-- As que já foram criadas (antes ficavam na configuração de quem criou) passam
-- a ser de todos. Com o mesmo nome em dois usuários, fica a mais antiga.
INSERT INTO panorama_colunas_personalizadas (tabela, id, nome, formula, formato, criado_por, criado_em)
SELECT c.tabela, (p ->> 'id')::BIGINT, btrim(p ->> 'nome'), p -> 'formula',
       coalesce(p ->> 'formato', 'Quantidade'), c.usuario, c.atualizado_em
FROM (
    SELECT usuario, tabela, config, atualizado_em FROM panorama_colunas_usuario
    UNION ALL
    SELECT NULL, tabela, config, atualizado_em FROM panorama_colunas
) c
CROSS JOIN LATERAL jsonb_array_elements(
    CASE WHEN jsonb_typeof(c.config -> 'personalizadas') = 'array' THEN c.config -> 'personalizadas' ELSE '[]'::jsonb END
) p
WHERE p ->> 'id' ~ '^[0-9]+$' AND btrim(coalesce(p ->> 'nome', '')) <> '' AND jsonb_typeof(p -> 'formula') = 'array'
ORDER BY (p ->> 'id')::BIGINT
ON CONFLICT DO NOTHING;

-- As definições agora ficam só na tabela acima.
UPDATE panorama_colunas_usuario SET config = config - 'personalizadas' WHERE config ? 'personalizadas';
UPDATE panorama_colunas SET config = config - 'personalizadas' WHERE config ? 'personalizadas';
