CREATE TABLE IF NOT EXISTS import_history (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id UUID NOT NULL,
    workspace_id UUID,
    service_id UUID NULL,
    source_format TEXT NOT NULL,
    filename TEXT NULL,
    routes_imported INT NOT NULL,
    routes_skipped INT NOT NULL DEFAULT 0,
    created_by UUID NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_import_history_workspace_created_at
    ON import_history(workspace_id, created_at DESC);

ALTER TABLE import_history ENABLE ROW LEVEL SECURITY;
ALTER TABLE import_history FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS org_isolation ON import_history;
CREATE POLICY org_isolation ON import_history
    USING (org_id = nullif(current_setting('app.current_org_id', true), '')::uuid)
    WITH CHECK (org_id = nullif(current_setting('app.current_org_id', true), '')::uuid);
