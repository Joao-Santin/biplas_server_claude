-- Dados p/ OP (Panorama de Injetados, tela Qualidade): o que vale para as OPs
-- de um produto. Um mesmo registro serve para um ou mais produtos (um "grupo"),
-- e cada produto está em no máximo um registro. Usado também pelo terminal de
-- operação.
CREATE TABLE panorama_dados_op (
    id             BIGSERIAL        PRIMARY KEY,
    -- 1 a 6.
    criticidade    SMALLINT         NOT NULL CHECK (criticidade BETWEEN 1 AND 6),
    -- Código (eGestor) do produto usado como volume (caixa, saco...).
    tipo_volume    BIGINT           NOT NULL,
    qtd_volume     DOUBLE PRECISION NOT NULL CHECK (qtd_volume > 0),
    atencoes       TEXT             NOT NULL DEFAULT '',
    criado_em      TIMESTAMPTZ      NOT NULL DEFAULT now(),
    atualizado_em  TIMESTAMPTZ      NOT NULL DEFAULT now(),
    atualizado_por TEXT
);

-- Produtos (código eGestor) de cada registro. A chave primária garante que um
-- produto não fica em dois registros.
CREATE TABLE panorama_dados_op_itens (
    cod_produto BIGINT PRIMARY KEY,
    dado_op_id  BIGINT NOT NULL REFERENCES panorama_dados_op (id) ON DELETE CASCADE
);

CREATE INDEX panorama_dados_op_itens_dado_idx ON panorama_dados_op_itens (dado_op_id);
