-- SPDX-FileCopyrightText: Copyright Logically Magic Inc. <hello@logicallymagic.com>
-- SPDX-FileCopyrightText: Copyright Hamid Jahanzad <Hamid@Jahanzad.com>
-- SPDX-FileCopyrightText: Copyright Contributors to the Serv8:Problem
-- SPDX-License-Identifier: Apache-2.0

-- Serv8:Problem - recurrence clustering and the known error database. Five
-- domain tables, all env-scoped and FORCE-RLS (design
-- `serv8-problem/DESIGN.md` section 3).

CREATE SCHEMA IF NOT EXISTS problem;
-- pgvector for the embedding columns.
CREATE EXTENSION IF NOT EXISTS vector;

CREATE TABLE IF NOT EXISTS problem.clusters (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    env_id          UUID NOT NULL,
    label           TEXT NOT NULL,
    size            INTEGER NOT NULL DEFAULT 0,
    cohesion        DOUBLE PRECISION NOT NULL DEFAULT 0,
    state           TEXT NOT NULL DEFAULT 'open'
        CHECK (state IN ('open', 'promoted', 'dismissed')),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS problem.problems (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    env_id          UUID NOT NULL,
    title           TEXT NOT NULL,
    state           TEXT NOT NULL DEFAULT 'candidate'
        CHECK (state IN ('candidate', 'confirmed', 'resolved', 'closed')),
    root_cause      TEXT,
    item_id         UUID,
    occurrence_count INTEGER NOT NULL DEFAULT 0,
    problem_manager_sub TEXT,
    cluster_id      UUID REFERENCES problem.clusters (id) ON DELETE SET NULL,
    confirmed_at    TIMESTAMPTZ,
    resolved_at     TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS idx_problem_problems_state
    ON problem.problems (env_id, state);

CREATE TABLE IF NOT EXISTS problem.problem_incident_links (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    env_id          UUID NOT NULL,
    problem_id      UUID NOT NULL REFERENCES problem.problems (id) ON DELETE CASCADE,
    incident_id     UUID NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- A problem's occurrence count reflects DISTINCT linked incidents.
    CONSTRAINT problem_incident_links_key UNIQUE (problem_id, incident_id)
);

CREATE TABLE IF NOT EXISTS problem.known_errors (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    env_id          UUID NOT NULL,
    problem_id      UUID NOT NULL REFERENCES problem.problems (id) ON DELETE CASCADE,
    symptom         TEXT NOT NULL,
    workaround      TEXT NOT NULL,
    state           TEXT NOT NULL DEFAULT 'draft'
        CHECK (state IN ('draft', 'published', 'retired')),
    published_by    TEXT,
    published_at    TIMESTAMPTZ,
    embedding       vector(768),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- Publishing is a human decision and names the human.
    CONSTRAINT known_errors_published_attribution CHECK (
        state <> 'published' OR published_by IS NOT NULL
    )
);

CREATE INDEX IF NOT EXISTS idx_problem_known_errors_state
    ON problem.known_errors (env_id, state);

CREATE TABLE IF NOT EXISTS problem.incident_embeddings (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    env_id          UUID NOT NULL,
    incident_id     UUID NOT NULL,
    embedding       vector(768) NOT NULL,
    cluster_id      UUID REFERENCES problem.clusters (id) ON DELETE SET NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- A re-closed incident updates its embedding in place rather than adding a
    -- second one.
    CONSTRAINT incident_embeddings_incident_key UNIQUE (env_id, incident_id)
);

-- HNSW indexes for the nearest-neighbour search. Created only when the index
-- does not already exist so a re-applied migration converges.
DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE n.nspname = 'problem' AND c.relname = 'idx_known_errors_embedding'
    ) THEN
        CREATE INDEX idx_known_errors_embedding
            ON problem.known_errors USING hnsw (embedding vector_cosine_ops);
    END IF;
    IF NOT EXISTS (
        SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE n.nspname = 'problem' AND c.relname = 'idx_incident_embeddings_embedding'
    ) THEN
        CREATE INDEX idx_incident_embeddings_embedding
            ON problem.incident_embeddings USING hnsw (embedding vector_cosine_ops);
    END IF;
END $$;

-- Only a published known error may be matched, and an agent may draft but never
-- publish. Enforced in storage so no path can publish by omission.
CREATE OR REPLACE FUNCTION problem.guard_known_error_publish() RETURNS TRIGGER
LANGUAGE plpgsql AS $fn$
BEGIN
    IF NEW.state = 'published' AND OLD.state <> 'published'
       AND (NEW.published_by IS NULL OR NEW.published_by = '') THEN
        RAISE EXCEPTION 'publishing a known error needs a named problem manager'
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END;
$fn$;

DROP TRIGGER IF EXISTS known_errors_publish ON problem.known_errors;
CREATE TRIGGER known_errors_publish
    BEFORE UPDATE ON problem.known_errors
    FOR EACH ROW EXECUTE FUNCTION problem.guard_known_error_publish();

-- ---------------------------------------------------------------------------
-- embedding_migrations - the re-embed operator run
-- ---------------------------------------------------------------------------
-- Changing the embedding model invalidates every stored vector, and vectors from
-- two models are not comparable - not approximately, not after normalisation - so
-- the run is explicit, resumable and visible. A lookup refuses while one is in
-- flight rather than answering with numbers that look like similarity and are
-- not.
CREATE TABLE IF NOT EXISTS problem.embedding_migrations (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    env_id          UUID NOT NULL,
    target_model    TEXT NOT NULL,
    state           TEXT NOT NULL DEFAULT 'running'
        CHECK (state IN ('running', 'paused', 'completed', 'failed')),
    done            BIGINT NOT NULL DEFAULT 0,
    total           BIGINT NOT NULL DEFAULT 0,
    started_by      TEXT NOT NULL,
    started_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- Progress never runs past the work it describes.
    CONSTRAINT embedding_migrations_progress CHECK (done >= 0 AND done <= total)
);

-- At most one run in flight. Two would interleave rows from two models and leave
-- the table in a state nobody can name.
CREATE UNIQUE INDEX IF NOT EXISTS embedding_migrations_one_running
    ON problem.embedding_migrations (env_id) WHERE state = 'running';

DO $$
DECLARE t TEXT;
BEGIN
    FOR t IN
        SELECT c.relname FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE n.nspname = 'problem' AND c.relkind = 'r'
          AND c.relname NOT IN ('outbox', 'audit_journal')
    LOOP
        EXECUTE format('ALTER TABLE problem.%I ENABLE ROW LEVEL SECURITY', t);
        EXECUTE format('ALTER TABLE problem.%I FORCE ROW LEVEL SECURITY', t);
        EXECUTE format('DROP POLICY IF EXISTS %I_dml ON problem.%I', t, t);
        EXECUTE format(
            'CREATE POLICY %I_dml ON problem.%I '
            'USING (sentin8_context_initialized() AND env_id = sentin8_current_env_id()) '
            'WITH CHECK (sentin8_context_initialized() AND env_id = sentin8_current_env_id())',
            t, t);
    END LOOP;
END $$;

CREATE TABLE IF NOT EXISTS problem.outbox (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    env_id          UUID NOT NULL,
    event_type      TEXT NOT NULL,
    stream_family   TEXT NOT NULL,
    payload         JSONB NOT NULL,
    publisher_id_token  TEXT,
    publisher_subject   TEXT,
    relayed         BOOLEAN NOT NULL DEFAULT false,
    relayed_at      TIMESTAMPTZ,
    relay_attempts  INT NOT NULL DEFAULT 0,
    next_retry_at   TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_problem_outbox_unrelayed
    ON problem.outbox (created_at) WHERE relayed = false;
ALTER TABLE problem.outbox ENABLE ROW LEVEL SECURITY;
ALTER TABLE problem.outbox FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS outbox_select ON problem.outbox;
CREATE POLICY outbox_select ON problem.outbox FOR SELECT
    USING (sentin8_context_initialized() AND env_id = sentin8_current_env_id());
DROP POLICY IF EXISTS outbox_insert ON problem.outbox;
CREATE POLICY outbox_insert ON problem.outbox FOR INSERT
    WITH CHECK (sentin8_context_initialized() AND env_id = sentin8_current_env_id());
DROP POLICY IF EXISTS outbox_update ON problem.outbox;
CREATE POLICY outbox_update ON problem.outbox FOR UPDATE
    USING (sentin8_context_initialized() AND env_id = sentin8_current_env_id())
    WITH CHECK (sentin8_context_initialized() AND env_id = sentin8_current_env_id());

CREATE OR REPLACE FUNCTION problem.problem_notify_outbox() RETURNS TRIGGER
LANGUAGE plpgsql AS $fn$
BEGIN
    PERFORM pg_notify('problem_outbox_changed', '');
    RETURN NEW;
END;
$fn$;
DROP TRIGGER IF EXISTS outbox_notify_trigger ON problem.outbox;
CREATE TRIGGER outbox_notify_trigger
    AFTER INSERT ON problem.outbox
    FOR EACH ROW EXECUTE FUNCTION problem.problem_notify_outbox();

CREATE TABLE IF NOT EXISTS problem.audit_journal (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    env_id          UUID NOT NULL,
    action          TEXT NOT NULL,
    target_resource_type TEXT,
    target_resource_id    TEXT,
    actor_user_id   TEXT,
    actor_subject_type TEXT,
    severity        TEXT NOT NULL DEFAULT 'info',
    correlation_id  TEXT,
    before_state    JSONB,
    after_state     JSONB,
    details         JSONB,
    pushed          BOOLEAN NOT NULL DEFAULT false,
    pushed_at       TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_problem_audit_journal_unpushed
    ON problem.audit_journal (created_at) WHERE pushed = false;
ALTER TABLE problem.audit_journal ENABLE ROW LEVEL SECURITY;
ALTER TABLE problem.audit_journal FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS audit_journal_dml ON problem.audit_journal;
CREATE POLICY audit_journal_dml ON problem.audit_journal
    USING (sentin8_context_initialized() AND env_id = sentin8_current_env_id())
    WITH CHECK (sentin8_context_initialized() AND env_id = sentin8_current_env_id());

GRANT USAGE ON SCHEMA problem TO serv8_problem_service;
GRANT SELECT, INSERT, UPDATE, DELETE ON
    problem.problems, problem.known_errors, problem.problem_incident_links,
    problem.clusters, problem.incident_embeddings, problem.embedding_migrations,
    problem.outbox
    TO serv8_problem_service;

-- The audit journal is append-only to the service and updatable only for
-- the relay watermark. No DELETE: an audit trail that can be deleted is
-- not an audit trail, and the pusher is what marks a row delivered.
GRANT SELECT, INSERT, UPDATE (pushed, pushed_at) ON problem.audit_journal
    TO serv8_problem_service;
