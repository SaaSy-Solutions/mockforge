-- Platform-wide bounds on Fly machine creation (#1985).
--
-- 1. A spend stop: one platform row. While `active`, every new Fly machine is
--    refused (existing machines keep running) until a site admin clears it
--    through DELETE /api/v1/admin/fly/spend-stop. The spend-alert worker sets
--    it when the month-to-date Fly compute estimate crosses
--    MOCKFORGE_FLY_SPEND_STOP_USD. It is a row, not process state, so every
--    replica sees the same answer. `fly_spend_stop_events` keeps an
--    append-only history of every trip and clear.
-- 2. `fly_machine_admission`, the single admission decision for a new Fly
--    machine: it takes a platform-wide transaction lock, reads the stop, and
--    counts live Fly machines across every organization against the ceiling
--    the caller passes (MOCKFORGE_FLY_MAX_LIVE_MACHINES). Callers run it in
--    the same transaction that then records the machine, so concurrent
--    creators queue on the lock and the count cannot overshoot.
--
-- Additive only: the running binary neither reads the table nor calls the
-- function, so it keeps working while this is applied.

-- Platform data, not tenant data: no org policy. Request roles must not
-- read or change it directly. RLS with no policy and no FORCE denies every
-- non-owner role; the SECURITY DEFINER function below and the owner-pool
-- worker and admin handler are the only readers and writers.
CREATE TABLE fly_spend_stop (
    singleton BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (singleton),
    active BOOLEAN NOT NULL DEFAULT FALSE,
    tripped_at TIMESTAMPTZ,
    estimate_cents BIGINT,
    ceiling_cents BIGINT,
    cleared_at TIMESTAMPTZ,
    cleared_by UUID
);
INSERT INTO fly_spend_stop (singleton) VALUES (TRUE);
REVOKE ALL ON fly_spend_stop FROM PUBLIC;
ALTER TABLE fly_spend_stop ENABLE ROW LEVEL SECURITY;

-- One row per trip and per clear. Platform data like the stop itself; the
-- audit log cannot hold it because its rows belong to an organization.
CREATE TABLE fly_spend_stop_events (
    id BIGSERIAL PRIMARY KEY,
    event TEXT NOT NULL CHECK (event IN ('tripped', 'cleared')),
    occurred_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    estimate_cents BIGINT,
    ceiling_cents BIGINT,
    actor_user_id UUID
);
REVOKE ALL ON fly_spend_stop_events FROM PUBLIC;
ALTER TABLE fly_spend_stop_events ENABLE ROW LEVEL SECURITY;
CREATE FUNCTION fly_spend_stop_events_append_only() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'fly_spend_stop_events is append-only';
END $$;
CREATE TRIGGER fly_spend_stop_events_append_only
BEFORE UPDATE OR DELETE ON fly_spend_stop_events
FOR EACH ROW EXECUTE FUNCTION fly_spend_stop_events_append_only();
CREATE TRIGGER fly_spend_stop_events_no_truncate
BEFORE TRUNCATE ON fly_spend_stop_events
FOR EACH STATEMENT EXECUTE FUNCTION fly_spend_stop_events_append_only();

-- Audit event for a site admin clearing the stop (recorded with org_id nil).
-- Mirrors `AuditEventType::FlySpendStopCleared`.
ALTER TYPE audit_event_type ADD VALUE IF NOT EXISTS 'fly_spend_stop_cleared';

-- Whether a hosted mock row holds a Fly machine for the platform count.
-- It does when Fly reported a machine id, while it is admitted for Fly
-- (`fly_admitted` true), or when it is marked as a Fly deployment from before
-- admission existed (no `fly_admitted` key). The deployer sets
-- `fly_admitted` false when a failed deploy is confirmed to have left no
-- machine, which releases the slot. Stopped machines still exist and count.
-- Callers also require `capacity_reserved`.
CREATE FUNCTION fly_machine_counted(m JSONB) RETURNS BOOLEAN
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT COALESCE(
        m ? 'flyio_machine_id'
        OR m ->> 'fly_admitted' = 'true'
        OR ((m ->> 'hosting_backend' = 'flyio' OR m ->> 'backend' = 'flyio')
            AND NOT m ? 'fly_admitted'),
        FALSE)
$$;

CREATE INDEX idx_hosted_mocks_fly_reserved ON hosted_mocks (org_id)
WHERE capacity_reserved AND fly_machine_counted(metadata_json);

-- Returns only a verdict and the platform count, never tenant rows.
-- `p_existing` excludes a machine that is already counted (a restart, or the
-- provisioning of a row admitted at creation), and only when that row belongs
-- to the caller's bound organization.
-- The lock only serializes correctly under READ COMMITTED, where each
-- statement here takes a new snapshot after the lock and sees rows committed
-- by the previous holder. Any other isolation level is refused.
CREATE FUNCTION fly_machine_admission(p_existing UUID, p_ceiling INTEGER)
RETURNS TABLE (verdict TEXT, live BIGINT)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp AS $$
DECLARE stopped BOOLEAN; current_org UUID;
BEGIN
    IF current_setting('transaction_isolation') <> 'read committed' THEN
        RAISE EXCEPTION 'fly_machine_admission requires READ COMMITTED, not %',
            current_setting('transaction_isolation');
    END IF;
    -- One fixed key ('MFLYCAP') serializes every Fly admission platform-wide.
    PERFORM pg_advisory_xact_lock(5650494479233360);
    SELECT s.active INTO stopped FROM fly_spend_stop s WHERE s.singleton;
    -- A missing row fails closed.
    IF stopped IS DISTINCT FROM FALSE THEN
        RETURN QUERY SELECT 'spend_stop'::TEXT, NULL::BIGINT;
        RETURN;
    END IF;
    current_org := nullif(current_setting('app.current_org_id', true), '')::uuid;
    SELECT COUNT(*) INTO live FROM hosted_mocks h
    WHERE h.capacity_reserved
      AND fly_machine_counted(h.metadata_json)
      AND NOT (p_existing IS NOT NULL AND h.id = p_existing AND h.org_id = current_org);
    IF p_ceiling IS NULL OR live >= p_ceiling THEN
        RETURN QUERY SELECT 'ceiling'::TEXT, live;
        RETURN;
    END IF;
    RETURN QUERY SELECT 'admitted'::TEXT, live;
END $$;
