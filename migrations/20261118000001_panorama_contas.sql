-- Contas do Panorama de Injetados. A primeira conta criada é a do
-- administrador (já autorizada); as outras só entram depois que o
-- administrador autoriza, e abrem só as telas que ele liberar.
CREATE TABLE panorama_usuarios (
    id          BIGSERIAL   PRIMARY KEY,
    usuario     TEXT        NOT NULL,
    -- Argon2 (formato PHC: "$argon2id$v=19$...").
    senha_hash  TEXT        NOT NULL,
    admin       BOOLEAN     NOT NULL DEFAULT false,
    aprovado    BOOLEAN     NOT NULL DEFAULT false,
    -- Telas que pode abrir (ex.: 'necessidades', 'ops'). O administrador abre todas.
    telas       TEXT[]      NOT NULL DEFAULT '{}',
    criado_em   TIMESTAMPTZ NOT NULL DEFAULT now(),
    aprovado_em TIMESTAMPTZ
);

-- "João" e "joão" são o mesmo usuário.
CREATE UNIQUE INDEX panorama_usuarios_usuario_idx ON panorama_usuarios (lower(usuario));
-- Só um administrador.
CREATE UNIQUE INDEX panorama_usuarios_um_admin_idx ON panorama_usuarios ((true)) WHERE admin;

-- Sessões abertas (uma por computador em que a pessoa entrou).
CREATE TABLE panorama_sessoes (
    token      TEXT        PRIMARY KEY,
    usuario_id BIGINT      NOT NULL REFERENCES panorama_usuarios (id) ON DELETE CASCADE,
    criada_em  TIMESTAMPTZ NOT NULL DEFAULT now(),
    usada_em   TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX panorama_sessoes_usuario_idx ON panorama_sessoes (usuario_id);
