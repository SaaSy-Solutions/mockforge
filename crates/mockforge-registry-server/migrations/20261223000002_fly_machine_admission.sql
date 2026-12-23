-- Platform-wide bounds on Fly machine creation (#1985).
--
-- 1. A spend stop: one platform row. While `active`, every new Fly machine is
--    refused (existing machines keep running) until a site admin clears it
--    through DELETE /api/v1/admin/fly/spend-stop. The spend-alert worker sets
--    it when the month-to-date Fly compute estimate crosses
--    MOCKFORGE_FLY_SPEND_STOP_USD. It is a row, not process state, so every
--    replica sees the same answer.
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

-- A row is a live Fly machine while it holds capacity and either already
-- runs on Fly or was admitted for Fly and has not been placed elsewhere yet.
-- Stopped machines still hold capacity (and a Fly machine), so they count.
CREATE INDEX idx_hosted_mocks_fly_reserved ON hosted_mocks (id)
WHERE capacity_reserved AND (
    metadata_json ->> 'hosting_backend' = 'flyio'
    OR metadata_json ->> 'backend' = 'flyio'
    OR metadata_json ? 'flyio_machine_id'
    OR metadata_json ->> 'fly_admitted' = 'true'
);

-- Returns only a verdict and the platform count, never tenant rows.
-- `p_existing` excludes a machine that is already counted (a restart, or the
-- provisioning of a row admitted at creation), and only when that row belongs
-- to the caller's bound organization.
-- Callers use READ COMMITTED (the default): each statement here takes a new
-- snapshot after the lock, so it sees rows committed by the previous holder.
CREATE FUNCTION fly_machine_admission(p_existing UUID, p_ceiling INTEGER)
RETURNS TABLE (verdict TEXT, live BIGINT)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp AS $$
DECLARE stopped BOOLEAN; current_org UUID;
BEGIN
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
      AND (h.metadata_json ->> 'hosting_backend' = 'flyio'
           OR h.metadata_json ->> 'backend' = 'flyio'
           OR h.metadata_json ? 'flyio_machine_id'
           OR h.metadata_json ->> 'fly_admitted' = 'true')
      AND NOT (p_existing IS NOT NULL AND h.id = p_existing AND h.org_id = current_org);
    IF p_ceiling IS NULL OR live >= p_ceiling THEN
        RETURN QUERY SELECT 'ceiling'::TEXT, live;
        RETURN;
    END IF;
    RETURN QUERY SELECT 'admitted'::TEXT, live;
END $$;
