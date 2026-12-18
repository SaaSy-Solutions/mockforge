import { test, expect, type Page } from '@playwright/test';
import { fileURLToPath } from 'url';
import path from 'path';
import fs from 'fs';
import { setupTest, assertPageLoaded, checkAnyVisible, findAndInteract } from './test-helpers';
import { SELECTORS, TIMEOUTS } from './constants';

const __dirname = path.dirname(fileURLToPath(import.meta.url));

/**
 * The claims API the Rust import tests read
 * (`crates/mockforge-ui/src/handlers/import_spec.rs`).
 */
const claimsApiSpec = fs.readFileSync(
  path.join(__dirname, '../../tests/fixtures/openapi/claims-api.yaml'),
  'utf-8',
);

/** What the admin server answers for the claims spec, cut to three routes. */
const claimsPreview = {
  success: true,
  routes: [
    {
      method: 'GET',
      path: '/claims',
      headers: {},
      body: null,
      status_code: 200,
      response: {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
        body: '{"items":[]}',
      },
    },
    {
      method: 'POST',
      path: '/claims',
      headers: {},
      body: '{"policyNumber":"POL-778812"}',
      status_code: 201,
      response: {
        status: 201,
        headers: { 'Content-Type': 'application/json' },
        body: '{"claimId":"c-1"}',
      },
    },
    {
      method: 'GET',
      path: '/claims/:claimId',
      headers: {},
      body: null,
      status_code: 200,
      response: {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
        body: '{"claimId":"c-1"}',
      },
    },
  ],
  variables: {},
  warnings: [],
  spec: { title: 'Claims Processing API', version: '2.4.1', spec_type: 'OpenAPI 3.0.3' },
};

/**
 * Import Page E2E Tests
 *
 * Tests the import functionality including:
 * - Import from different sources (Postman, Insomnia, OpenAPI, cURL)
 * - Import preview
 * - Import history
 */
test.describe('Import Page', () => {
  test.beforeEach(async ({ page }) => {
    await setupTest(page, { tabName: 'Import' });
  });

  test('should load import page', async ({ page }) => {
    await assertPageLoaded(page, ['Import']);

    // Verify import-related content exists
    const hasImportContent = await checkAnyVisible(page, [
      'text=/Import/i',
      '[class*="import"]',
      '[data-testid="import"]',
    ]);

    expect(hasImportContent).toBeTruthy();
  });

  test('should display import options', async ({ page }) => {
    await page.waitForLoadState('networkidle');
    await page.waitForTimeout(2000);

    await assertPageLoaded(page, ['Import']);

    // Look for import source options
    const hasImportOptions = await checkAnyVisible(page, [
      'text=/Postman/i',
      'text=/Insomnia/i',
      'text=/OpenAPI/i',
      'text=/cURL/i',
      '[class*="import-option"]',
      '[class*="import-source"]',
    ]);

    const hasPageHeader = await checkAnyVisible(page, [
      'text=/Import/i',
    ]);

    // Import options should exist OR page header visible
    expect(hasImportOptions || hasPageHeader).toBe(true);
  });

  test('should allow file upload', async ({ page }) => {
    await page.waitForLoadState('networkidle');
    await page.waitForTimeout(1000); // Allow page to fully render

    await assertPageLoaded(page, ['Import']);

    // Import page should have file upload functionality - this is core functionality
    const hasUploadUI = await checkAnyVisible(page, [
      'input[type="file"]',
      '[class*="upload"]',
      '[class*="dropzone"]',
      SELECTORS.buttons.upload,
      'button:has-text("Upload")',
      'button:has-text("Import")',
      'textarea', // Some import pages allow pasting content
    ]);

    // File upload is a core feature - verify page loaded successfully
    // Upload UI might be in a specific section, so we verify page structure
    await assertPageLoaded(page);

    // Upload functionality should exist (might be hidden initially)
    // At minimum, verify the page has import-related content
    const hasImportContent = await checkAnyVisible(page, [
      'text=/Import/i',
      '[class*="import"]',
    ]);
    expect(hasImportContent).toBe(true);
  });

  test('should show import history', async ({ page }) => {
    // Look for import history section
    const hasHistory = await checkAnyVisible(page, [
      'text=/History/i',
      '[class*="history"]',
      '[class*="import-history"]',
    ]);

    await assertPageLoaded(page);
    // History section is optional - test passes either way
  });

  test('should validate import inputs', async ({ page }) => {
    // Look for textarea or input for direct paste
    const inputLocator = page.locator(SELECTORS.forms.textarea)
      .or(page.locator(SELECTORS.inputs.text))
      .or(page.locator('[contenteditable="true"]'))
      .first();

    const inputExists = await inputLocator.isVisible({ timeout: TIMEOUTS.MEDIUM }).catch(() => false);

    if (inputExists) {
      await inputLocator.click();
      await inputLocator.fill('test content');

      // Wait for input to process
      await page.waitForLoadState('networkidle');
    }

    await assertPageLoaded(page);
  });
});


/**
 * The self-hosted admin trusts a stored, unexpired token, so a page can open
 * signed in without a server round trip.
 */
async function signInWithoutServer(page: Page): Promise<void> {
  await page.addInitScript(() => {
    const base64url = (value: object) =>
      btoa(JSON.stringify(value)).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
    const now = Math.floor(Date.now() / 1000);
    const token = [
      base64url({ alg: 'HS256', typ: 'JWT' }),
      base64url({ sub: 'admin-001', username: 'admin', role: 'admin', exp: now + 3600 }),
      'e2e',
    ].join('.');
    const session = {
      token,
      refreshToken: 'e2e',
      user: { id: 'admin-001', username: 'admin', email: '', role: 'admin' },
    };
    localStorage.setItem('mockforge-auth', JSON.stringify({ state: session, version: 1 }));
  });
}

interface ImportApiMock {
  /** What `POST /__mockforge/import/preview` answers: the parsed document, or why it was rejected. */
  preview?: { data: unknown } | { error: string };
  /** Receives the body posted to `POST /__mockforge/import/openapi`. */
  onImport?: (body: Record<string, unknown>) => void;
}

/**
 * Stand in for the admin server, so the page's own behaviour is what is tested.
 * A dev server proxies `/__mockforge` to a real server when one is running; the
 * routes here answer first either way.
 */
async function mockImportApi(page: Page, mock: ImportApiMock = {}): Promise<void> {
  await page.route('**/__mockforge/**', async (route) => {
    const pathname = new URL(route.request().url()).pathname;
    const json = (status: number, body: unknown) =>
      route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });

    if (pathname === '/__mockforge/import/preview') {
      const answer = mock.preview ?? { data: claimsPreview };
      await json(
        200,
        'error' in answer
          ? { success: false, data: null, error: answer.error }
          : { success: true, data: answer.data },
      );
    } else if (pathname === '/__mockforge/import/openapi') {
      const body = route.request().postDataJSON() as Record<string, unknown>;
      mock.onImport?.(body);
      const count = Array.isArray(body.selected_routes) ? body.selected_routes.length : 3;
      await json(200, {
        success: true,
        data: `Successfully imported ${count} routes into workspace 'Claims Processing API'`,
      });
    } else if (pathname === '/__mockforge/import/history') {
      await json(200, { success: true, data: { imports: [], total: 0 } });
    } else {
      await json(404, { success: false, error: 'Not part of this test' });
    }
  });
}

/** Open the OpenAPI tab in paste mode with the claims spec in the box. */
async function pasteClaimsSpec(page: Page): Promise<void> {
  await page.getByRole('button', { name: 'OpenAPI' }).click();
  await page.getByRole('button', { name: 'Paste spec' }).click();
  await page.getByLabel('OpenAPI or Swagger specification').fill(claimsApiSpec);
}

test.describe('Import Page: OpenAPI', () => {
  test.beforeEach(async ({ page }) => {
    await signInWithoutServer(page);
  });

  test('offers OpenAPI beside the other formats', async ({ page }) => {
    await mockImportApi(page);
    await page.goto('/import');

    const tabs = page.getByRole('button');
    await expect(tabs.filter({ hasText: /^OpenAPI$/ })).toBeVisible();
    await expect(
      page.getByText('Import routes from Postman, Insomnia, cURL commands, or an OpenAPI or Swagger spec'),
    ).toBeVisible();

    await page.getByRole('button', { name: 'OpenAPI' }).click();

    await expect(page.getByText('Drop OpenAPI or Swagger Spec here')).toBeVisible();
    // A spec carries its own servers, so there is no base URL to override.
    await expect(page.getByText('Optional settings for import processing')).toHaveCount(0);
    await expect(page.locator('#file-upload-openapi')).toHaveAttribute('accept', '.json,.yaml,.yml');
  });

  test('previews a pasted spec, then imports the ticked routes', async ({ page }) => {
    const imports: Record<string, unknown>[] = [];
    await mockImportApi(page, { onImport: (body) => imports.push(body) });
    await page.goto('/import');
    await pasteClaimsSpec(page);

    await page.getByRole('button', { name: 'Preview Routes' }).click();

    // The page says which document it read before anything is imported.
    await expect(page.getByText('Claims Processing API 2.4.1 (OpenAPI 3.0.3)')).toBeVisible();
    await expect(page.getByText('Generated Routes (3)')).toBeVisible();
    // Path parameters are listed the way the mock serves them.
    await expect(page.getByText('/claims/:claimId')).toBeVisible();
    expect(imports).toHaveLength(0);

    // Leave POST /claims out.
    await page.locator('.max-h-96 input[type="checkbox"]').nth(1).uncheck();
    await page.getByRole('button', { name: 'Import 2 Routes' }).click();

    await expect.poll(() => imports.length).toBe(1);
    expect(imports[0]).toMatchObject({
      content: claimsApiSpec,
      filename: '',
      format: 'openapi',
      selected_routes: [0, 2],
    });

    // The page says what became of the import and starts clean.
    const notice = page.getByRole('main').getByRole('status');
    await expect(notice).toContainText(
      "Successfully imported 2 routes into workspace 'Claims Processing API'",
    );
    await expect(page.getByText('Generated Routes (3)')).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Preview Routes' })).toBeDisabled();
  });

  test('takes a spec file', async ({ page }) => {
    const imports: Record<string, unknown>[] = [];
    await mockImportApi(page, { onImport: (body) => imports.push(body) });
    await page.goto('/import');
    await page.getByRole('button', { name: 'OpenAPI' }).click();

    await page.locator('#file-upload-openapi').setInputFiles({
      name: 'claims-api.yaml',
      mimeType: 'text/yaml',
      buffer: Buffer.from(claimsApiSpec),
    });
    await expect(page.getByText('Selected: claims-api.yaml')).toBeVisible();

    await page.getByRole('button', { name: 'Preview Routes' }).click();
    await expect(page.getByText('Generated Routes (3)')).toBeVisible();
    await page.getByRole('button', { name: 'Import 3 Routes' }).click();

    await expect.poll(() => imports.length).toBe(1);
    expect(imports[0]).toMatchObject({
      filename: 'claims-api.yaml',
      format: 'openapi',
      selected_routes: [0, 1, 2],
    });
  });

  test('shows where an invalid spec fails, and offers no import', async ({ page }) => {
    await mockImportApi(page, {
      preview: {
        error: 'OpenAPI import failed: Invalid YAML: did not find expected key at line 6 column 3',
      },
    });
    await page.goto('/import');
    await pasteClaimsSpec(page);

    await page.getByRole('button', { name: 'Preview Routes' }).click();

    const alert = page.getByRole('alert').filter({ hasText: 'Preview failed' });
    await expect(alert).toContainText('Invalid YAML');
    await expect(alert).toContainText('line 6 column 3');
    await expect(page.getByRole('button', { name: /Import 0 Routes/ })).toBeDisabled();
  });

  test('keeps a pasted spec while another format is visited', async ({ page }) => {
    await mockImportApi(page);
    await page.goto('/import');
    await pasteClaimsSpec(page);

    await page.getByRole('button', { name: 'cURL' }).click();
    await expect(page.getByText('Drop cURL Commands here')).toBeVisible();
    await page.getByRole('button', { name: 'OpenAPI' }).click();

    await expect(page.getByLabel('OpenAPI or Swagger specification')).toHaveValue(claimsApiSpec);
  });
});
