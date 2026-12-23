import { isCloudMode } from './cloudMode';

/** MockForge Cloud: hosted mock states, quotas, auth and management API. */
export const CLOUD_DOCS_URL = 'https://docs.mockforge.dev/cloud/hosted-mocks.html';

/** The admin API of a MockForge you run yourself (localhost:9080). */
export const SELF_HOSTED_API_DOCS_URL = 'https://docs.mockforge.dev/api/admin-ui-rest.html';

/** The documentation for the MockForge this UI is talking to. */
export const docsUrl = (): string => (isCloudMode() ? CLOUD_DOCS_URL : SELF_HOSTED_API_DOCS_URL);
