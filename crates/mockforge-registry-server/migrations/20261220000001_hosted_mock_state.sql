ALTER TABLE hosted_mocks
    ADD COLUMN IF NOT EXISTS stateful BOOLEAN NOT NULL DEFAULT FALSE;

CREATE TABLE IF NOT EXISTS hosted_mock_state (
    deployment_id UUID NOT NULL REFERENCES hosted_mocks(id) ON DELETE CASCADE,
    org_id UUID NOT NULL,
    collection TEXT NOT NULL,
    item_id TEXT NOT NULL,
    body JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (deployment_id, collection, item_id)
);

CREATE INDEX IF NOT EXISTS idx_hosted_mock_state_org ON hosted_mock_state (org_id);

ALTER TABLE hosted_mock_state ENABLE ROW LEVEL SECURITY;
ALTER TABLE hosted_mock_state FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS org_isolation ON hosted_mock_state;
CREATE POLICY org_isolation ON hosted_mock_state
    USING (org_id = nullif(current_setting('app.current_org_id', true), '')::uuid)
    WITH CHECK (org_id = nullif(current_setting('app.current_org_id', true), '')::uuid);
