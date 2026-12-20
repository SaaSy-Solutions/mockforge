CREATE TABLE IF NOT EXISTS hosted_mock_webhook_secrets (
    deployment_id UUID NOT NULL REFERENCES hosted_mocks(id) ON DELETE CASCADE,
    org_id UUID NOT NULL,
    name TEXT NOT NULL,
    secret_encrypted TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (deployment_id, name)
);

CREATE INDEX IF NOT EXISTS idx_hosted_mock_webhook_secrets_org ON hosted_mock_webhook_secrets (org_id);

ALTER TABLE hosted_mock_webhook_secrets ENABLE ROW LEVEL SECURITY;
ALTER TABLE hosted_mock_webhook_secrets FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS org_isolation ON hosted_mock_webhook_secrets;
CREATE POLICY org_isolation ON hosted_mock_webhook_secrets
    USING (org_id = nullif(current_setting('app.current_org_id', true), '')::uuid)
    WITH CHECK (org_id = nullif(current_setting('app.current_org_id', true), '')::uuid);
