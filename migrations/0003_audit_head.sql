-- The end of the audit chain, kept beside the log. A chain alone shows a row that was changed or taken out of the
-- middle, but not that its newest rows are gone: what is left is still a whole chain, only shorter.
CREATE TABLE audit_head (
    id smallint PRIMARY KEY DEFAULT 1 CHECK (id = 1),
    seq bigint NOT NULL,
    hash bytea NOT NULL
);
INSERT INTO audit_head (seq, hash) SELECT seq, hash FROM audit_log ORDER BY seq DESC LIMIT 1;

-- Numbers and hashes go on from the head, not from the newest row that is left: when rows were removed, the hole
-- stays visible for ever, whatever is written after it.
CREATE OR REPLACE FUNCTION audit_append(
    p_actor uuid, p_name text, p_role text, p_action text, p_entity text, p_entity_id text, p_subject uuid,
    p_details jsonb
) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
    new_seq bigint;
    last_hash bytea;
    new_hash bytea;
    new_at timestamptz := clock_timestamp();
BEGIN
    -- One writer at a time, so that the chain has no fork. Held until the end of the transaction.
    PERFORM pg_advisory_xact_lock(7240116);
    SELECT seq + 1, hash INTO new_seq, last_hash FROM audit_head WHERE id = 1;
    new_seq := coalesce(new_seq, 1);
    last_hash := coalesce(last_hash, sha256(convert_to('ratib-genesis', 'UTF8')));
    new_hash := sha256(last_hash || audit_payload(new_seq, new_at, p_actor, p_name, p_role, p_action, p_entity,
                                                  coalesce(p_entity_id, ''), p_subject, coalesce(p_details, '{}')));
    INSERT INTO audit_log (seq, at, actor_id, actor_name, actor_role, action, entity, entity_id, subject_employee, details, prev_hash, hash)
    VALUES (new_seq, new_at, p_actor, p_name, p_role, p_action, p_entity, coalesce(p_entity_id, ''), p_subject,
            coalesce(p_details, '{}'), last_hash, new_hash);
    INSERT INTO audit_head (id, seq, hash) VALUES (1, new_seq, new_hash)
    ON CONFLICT (id) DO UPDATE SET seq = EXCLUDED.seq, hash = EXCLUDED.hash;
    RETURN new_seq;
END $$;

-- Walks the chain up to its head. Returns how many rows were checked and the first number that does not fit, if any:
-- a row that was changed, the row after one that was removed, or the first of the newest rows that are missing.
CREATE OR REPLACE FUNCTION audit_verify(OUT checked bigint, OUT broken_at bigint) LANGUAGE plpgsql AS $$
DECLARE
    r record;
    expected_prev bytea := sha256(convert_to('ratib-genesis', 'UTF8'));
    head_seq bigint;
    head_hash bytea;
    newest bigint;
BEGIN
    checked := 0;
    broken_at := NULL;
    -- In one statement, so that both are from the same moment. Rows written while this walks come after them.
    SELECT (SELECT seq FROM audit_head), (SELECT hash FROM audit_head), (SELECT max(seq) FROM audit_log)
      INTO head_seq, head_hash, newest;
    FOR r IN SELECT * FROM audit_log WHERE seq <= newest ORDER BY seq LOOP
        checked := checked + 1;
        IF r.seq <> checked OR r.prev_hash <> expected_prev OR r.hash <> sha256(r.prev_hash || audit_payload(
               r.seq, r.at, r.actor_id, r.actor_name, r.actor_role, r.action, r.entity, r.entity_id,
               r.subject_employee, r.details)) THEN
            broken_at := r.seq;
            RETURN;
        END IF;
        expected_prev := r.hash;
    END LOOP;
    IF checked <> coalesce(head_seq, 0) THEN
        broken_at := least(checked, coalesce(head_seq, 0)) + 1;
    ELSIF head_hash <> expected_prev THEN
        broken_at := checked;
    END IF;
END $$;
