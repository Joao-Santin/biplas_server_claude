-- FIQI - Ficha de Inspeção de Qualidade Individual (Panorama de Injetados, tela
-- Qualidade): ferramentas necessárias, o que inspecionar na peça, como operar a
-- máquina, observações e anexos (fotos, desenhos técnicos...). Cada registro de
-- Dados p/ OP pode apontar para uma FIQI.

-- Arquivos anexados. Ficam no banco (entram no backup e todos os programas leem
-- pelo servidor). Não são apagados quando saem de uma FIQI: as versões antigas
-- continuam apontando para eles.
CREATE TABLE panorama_fiqi_anexos (
    id         BIGSERIAL   PRIMARY KEY,
    -- Nome do arquivo como foi enviado (ex.: "tampa_frente.jpg").
    nome       TEXT        NOT NULL,
    -- Tipo MIME (image/jpeg, image/png, application/pdf...).
    tipo       TEXT        NOT NULL,
    tamanho    INTEGER     NOT NULL,
    dados      BYTEA       NOT NULL,
    criado_em  TIMESTAMPTZ NOT NULL DEFAULT now(),
    criado_por TEXT
);

CREATE TABLE panorama_fiqi (
    id             BIGSERIAL   PRIMARY KEY,
    nome           TEXT        NOT NULL,
    -- Códigos (eGestor) dos produtos usados como ferramenta, na ordem escolhida.
    ferramentas    BIGINT[]    NOT NULL DEFAULT '{}',
    inspecao       TEXT        NOT NULL DEFAULT '',
    operacao       TEXT        NOT NULL DEFAULT '',
    observacoes    TEXT        NOT NULL DEFAULT '',
    -- [{"id": 1, "nome": "frente.jpg", "tipo": "image/jpeg", "tamanho": 123}, ...], na ordem.
    anexos         JSONB       NOT NULL DEFAULT '[]',
    criado_em      TIMESTAMPTZ NOT NULL DEFAULT now(),
    atualizado_em  TIMESTAMPTZ NOT NULL DEFAULT now(),
    atualizado_por TEXT,
    versao         INTEGER     NOT NULL DEFAULT 1
);

-- "FIQI Tampa" e "fiqi tampa" são a mesma.
CREATE UNIQUE INDEX panorama_fiqi_nome_idx ON panorama_fiqi (lower(nome));

-- FIQI em uso em Dados p/ OP não pode ser excluída (o registro mudaria sem versão nova).
ALTER TABLE panorama_dados_op ADD COLUMN fiqi BIGINT REFERENCES panorama_fiqi (id);
