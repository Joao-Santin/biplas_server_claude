-- Dados p/ OP: checklist chamada pela criticidade e checklist de setup.
-- Opcionais; se a checklist for excluída, o registro fica sem ela.
ALTER TABLE panorama_dados_op
    ADD COLUMN checklist_criticidade BIGINT REFERENCES panorama_checklists (id) ON DELETE SET NULL,
    ADD COLUMN checklist_setup       BIGINT REFERENCES panorama_checklists (id) ON DELETE SET NULL;
