-- Apurador de Ponto (interface_rh3): o AFD do relógio de ponto e as
-- informações adicionais (pontos manuais, folgas, turnos, desligamentos,
-- tags de acesso...). As duas tabelas só crescem: cada envio é uma versão
-- nova e a mais recente é a que vale. As antigas ficam para recuperar algo.

-- Arquivo AFD como veio do relógio (Windows-1252), sem conversão.
CREATE TABLE rh_afd (
    id           BIGSERIAL   PRIMARY KEY,
    enviado_em   TIMESTAMPTZ NOT NULL DEFAULT now(),
    nome_arquivo TEXT,
    conteudo     BYTEA       NOT NULL,
    -- sha256 do conteúdo em hexadecimal: reenviar o mesmo arquivo não cria versão nova.
    sha256       TEXT        NOT NULL,
    tamanho      INTEGER     NOT NULL,
    usuario      TEXT,
    maquina      TEXT
);

-- JSON das informações adicionais, no formato do programa.
CREATE TABLE rh_info_adicional (
    id       BIGSERIAL   PRIMARY KEY,
    salvo_em TIMESTAMPTZ NOT NULL DEFAULT now(),
    dados    JSONB       NOT NULL,
    usuario  TEXT,
    maquina  TEXT
);
