-- Checklists de inspeção (Panorama de Injetados, tela Qualidade): modelos de
-- checklist para atividades diferentes (setup de máquina, qualidade da peça...).
-- O terminal de operação preenche; as respostas ficam em outra tabela (futura),
-- apontando para o `id` de cada item.
CREATE TABLE panorama_checklists (
    id             BIGSERIAL   PRIMARY KEY,
    nome           TEXT        NOT NULL,
    -- Para que serve / quando usar.
    descricao      TEXT        NOT NULL DEFAULT '',
    -- Níveis de criticidade (Dados P/ OP) em que a checklist é chamada; vazio = nenhum.
    criticidades   SMALLINT[]  NOT NULL DEFAULT '{}',
    -- [{"id": 1, "descricao": "...", "opcoes": ["Sim", "Não", "Não aplica"]}, ...], na ordem.
    itens          JSONB       NOT NULL,
    criado_em      TIMESTAMPTZ NOT NULL DEFAULT now(),
    atualizado_em  TIMESTAMPTZ NOT NULL DEFAULT now(),
    atualizado_por TEXT
);

-- "Setup" e "setup" são a mesma checklist.
CREATE UNIQUE INDEX panorama_checklists_nome_idx ON panorama_checklists (lower(nome));
