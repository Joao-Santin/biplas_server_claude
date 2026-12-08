-- Versões dos documentos da Qualidade (Dados p/ OP e checklists). Cada
-- gravação que muda algo cria uma versão nova (1, 2, 3...; o Panorama mostra
-- 1.0, 1.1 ... 1.9, 2.0...). Cada versão guarda o documento inteiro como era,
-- para uma produção concluída apontar para (documento, id, versão) e a
-- auditoria ver exatamente o que foi considerado.
-- Checklist em uso em Dados p/ OP não pode ser excluída: com ON DELETE SET NULL
-- o registro mudaria sem ganhar versão nova.
ALTER TABLE panorama_dados_op
    DROP CONSTRAINT panorama_dados_op_checklist_criticidade_fkey,
    DROP CONSTRAINT panorama_dados_op_checklist_setup_fkey,
    ADD CONSTRAINT panorama_dados_op_checklist_criticidade_fkey
        FOREIGN KEY (checklist_criticidade) REFERENCES panorama_checklists (id),
    ADD CONSTRAINT panorama_dados_op_checklist_setup_fkey
        FOREIGN KEY (checklist_setup) REFERENCES panorama_checklists (id);

ALTER TABLE panorama_dados_op ADD COLUMN versao INTEGER NOT NULL DEFAULT 1;
ALTER TABLE panorama_checklists ADD COLUMN versao INTEGER NOT NULL DEFAULT 1;

-- Sem chave estrangeira: as versões ficam mesmo depois que o documento é excluído.
CREATE TABLE panorama_qualidade_versoes (
    -- 'dados_op' ou 'checklist'.
    documento  TEXT        NOT NULL,
    doc_id     BIGINT      NOT NULL,
    versao     INTEGER     NOT NULL CHECK (versao >= 1),
    -- O documento como a API devolve (o mesmo JSON do GET).
    dados      JSONB       NOT NULL,
    criado_em  TIMESTAMPTZ NOT NULL DEFAULT now(),
    criado_por TEXT,
    PRIMARY KEY (documento, doc_id, versao)
);

-- O que já existe vira a versão 1.
INSERT INTO panorama_qualidade_versoes (documento, doc_id, versao, dados, criado_em, criado_por)
SELECT 'dados_op', d.id, 1,
       jsonb_build_object(
           'id', d.id,
           'produtos', COALESCE((SELECT array_agg(i.cod_produto ORDER BY i.cod_produto)
                                 FROM panorama_dados_op_itens i WHERE i.dado_op_id = d.id), '{}'),
           'criticidade', d.criticidade,
           'checklist_criticidade', d.checklist_criticidade,
           'checklist_setup', d.checklist_setup,
           'tipo_volume', d.tipo_volume,
           'qtd_volume', d.qtd_volume,
           'atencoes', d.atencoes,
           'criado_em', d.criado_em,
           'atualizado_em', d.atualizado_em,
           'atualizado_por', d.atualizado_por,
           'versao', 1),
       d.atualizado_em, d.atualizado_por
FROM panorama_dados_op d;

INSERT INTO panorama_qualidade_versoes (documento, doc_id, versao, dados, criado_em, criado_por)
SELECT 'checklist', c.id, 1,
       jsonb_build_object(
           'id', c.id,
           'nome', c.nome,
           'descricao', c.descricao,
           'criticidades', c.criticidades,
           'itens', c.itens,
           'criado_em', c.criado_em,
           'atualizado_em', c.atualizado_em,
           'atualizado_por', c.atualizado_por,
           'versao', 1),
       c.atualizado_em, c.atualizado_por
FROM panorama_checklists c;
