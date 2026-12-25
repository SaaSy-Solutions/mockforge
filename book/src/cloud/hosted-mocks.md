# Hosted Mocks (MockForge Cloud)

> **This page is about MockForge Cloud**, the service at `app.mockforge.dev`. If you run MockForge yourself, see [Self-hosted MockForge](#self-hosted-mockforge) for the matching pages.

A hosted mock is a mock API that MockForge Cloud runs for you at a public URL. You deploy it from an OpenAPI spec, a service or a configuration on the **Hosted Mocks** page.

## States

The **Status** column shows one state for each mock.

| State | What it means | What to do |
|-------|---------------|------------|
| `pending`, `deploying` | The mock is being set up. Calls are refused until it is active. | Wait, then press **Refresh**. If it does not become active, read the **Events** tab in its details. |
| `active` | The mock is running and answers calls. | Nothing. |
| `unhealthy` | The mock is deployed but fails its health check, so calls may fail. | Read the **Events** and **Logs** tabs. After more than 15 minutes in this state the mock is marked `failed`. |
| `quota exhausted` | The mock works, but the monthly request allowance is spent. Calls get HTTP 429. | Wait for the allowance to reset on the first of the month (UTC), or upgrade. Redeploying does not help. |
| `failed` | The deployment did not complete, or the mock was unhealthy for too long. The reason is shown on its row. | Fix the cause, for example an invalid spec or a spec URL that cannot be fetched, then press **Redeploy**. |
| `stopped` | Someone stopped the mock. Calls are refused. | Press **Start**. |

The API reports a quota problem as `"health_status": "quota_exhausted"` on a mock whose `status` is still `active`.

## Plans and request quotas

| | Free | Pro | Team |
|---|---|---|---|
| Hosted mocks | 1 | 3 | 10 |
| Requests per month | 10,000 | 250,000 | 1,000,000 |
| Requests per second, per mock | 10 | 100 | 1,000 |
| Request body size | 1 MB | 10 MB | 50 MB |

What happens at a limit:

- **Monthly requests on Free:** calls get HTTP 429 until the first of the next month (UTC) or until you upgrade. The allowance is shared by every Free organization you own.
- **Monthly requests on Pro and Team:** mocks keep answering. The organization owner is notified as usage crosses 75%, 90% and 100%.
- **Requests per second:** the extra calls get HTTP 429. Slow down and retry.
- **Request body size:** the call gets HTTP 413.

To tell the two kinds of 429 apart, look at the mock's status. `quota exhausted` is the monthly allowance. Any other status points to the per-second limit.

## Auth enforcement

Each hosted mock has a setting, `enforce_auth`, that decides whether calls must carry the credentials your spec declares under `security`.

- **On:** a call without the declared API key, bearer token or other credential gets HTTP 401. If your spec has an example for that operation's 401 response, the mock returns it.
- **Off:** the mock answers every call, whatever the spec declares.

The mock checks that a credential is **present**. It does not check that its value is valid, so any API key works.

What auth that is on covers:

- **Spec operations** follow the spec's own `security`. An operation the spec marks public still answers without credentials; the mock's details say how many there are.
- **Routes defined in your mock's config** require the credentials your spec's top-level `security` asks for (or, if it sets none, any scheme the spec declares), even if the spec marks operations public.
- A configured `GET` or `HEAD` `/health/live` stays open for the platform's health probe.
- If the spec declares no security scheme, nothing is required. The mock's row and details warn that it is publicly reachable.
- For a mock on an isolated runtime, MockForge Cloud can't check the spec the mock loads, so its details say coverage can't be checked here.

New mocks have the setting on, unless you clear **Require the API credentials declared in the spec** when you deploy. **Mocks created before the setting existed have it off**, so that calls that already worked would not start failing.

To turn it on for an existing mock, open **Hosted Mocks** and press **Turn on auth** on the mock. What happens next depends on where the mock runs:

- **Shared runtime:** the change takes effect at once. The mock stays active and keeps serving the spec it already has, even if the spec at its URL has changed or cannot be reached.
- **Isolated runtime,** or a mock MockForge Cloud holds no copy of the spec for: the mock redeploys and loads its spec again from its URL or upload. Changes to the spec since the last deploy take effect too, and traffic may be briefly interrupted.

The warning is on the mock's row, or in its details if MockForge Cloud holds no copy of the spec to check.

You can also change the setting through the API. Send `false` to turn it off again:

```bash
curl -X POST https://api.mockforge.dev/api/v1/hosted-mocks/$DEPLOYMENT_ID/redeploy \
  -H "Authorization: Bearer $MOCKFORGE_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"enforce_auth": true}'
```

## Where a mock runs

Some features depend on where a mock runs. Its URL tells you:

- **Shared runtime:** the URL contains `/mocks/{organization id}/{slug}`. Free mocks always run here.
- **Isolated runtime:** any other URL. Mocks on paid plans can run here.

| Feature | Shared runtime | Isolated runtime |
|---------|----------------|------------------|
| Stateful mode | Yes | No |
| Override rules | Yes | Yes |
| Management API and its docs page | No | Yes |

## Stateful mode

Stateful mode makes a mock remember what you create, change and delete. Choose it when you deploy. It works on the shared runtime only.

It applies to paths with one or two segments that your spec declares:

- A collection, such as `/claims`
- An item in a collection, such as `/claims/{id}`

Longer paths, such as `/claims/{id}/notes` or `/v1/claims/{id}`, are not stateful and return generated responses. A two-segment path is stateful only when its second segment is a parameter, so `/v1/claims` is not stateful either.

| Call | Result |
|------|--------|
| `POST /claims` | 201 and the stored item. The `id` comes from the body if it is a string, and is generated otherwise. |
| `POST /claims` with an `id` that already exists | 409. This is the only case that returns 409. |
| `GET /claims` | 200 and every stored item. The list is empty until you create something. |
| `GET`, `PUT`, `PATCH` or `DELETE` on an unknown id | 404 |
| `POST`, `PUT` or `PATCH` with a body that is not a JSON object | 400 |
| `POST` when the mock is full | 507 |

A mock stores up to 100 items on Free, 1,000 on Pro and 10,000 on Team. To clear them, reset the mock's state from **Hosted Mocks**.

## Override rules

Override rules change parts of a generated response without editing the spec. In Cloud, open **Overrides**, choose the hosted mock, edit the rules and press **Save changes**. The switch beside each rule, and the one in its Edit view, shows whether it is enabled; a disabled rule is kept but not applied. A token such as `{{uuid}}` in a patch value gets a fresh value on every response.

On the shared runtime, the next request after a save uses the new rules. On the isolated runtime, a running mock normally uses them at once. If it cannot be reached, the page says so, and the rules apply when the mock restarts.

For the rule format, see [Response Override Rules](../user-guide/http-mocking/custom-responses.md#response-override-rules).

## Request log and usage counters

The request log and the usage counter do not count the same things, so their totals can differ.

**Request log.** Open a mock's details. Calls to a mock on the shared runtime are in the **Captures** tab, and calls to a mock on the isolated runtime are in the **Requests** tab. Calls that got an error response are included. Calls refused with 429 before they reach the mock are not. Entries are kept for 1 day on Free, 7 days on Pro and 30 days on Team.

**Usage counter.** This is the number compared with your monthly quota.

| | Counted |
|---|---|
| Free | Every call that is let through to the mock, including calls that end in an error response |
| Pro and Team | Calls that got a 2xx response |
| Calls refused with 429 | Never |
| MockForge's own health checks | Never |

The counter starts again on the first of each month (UTC).

## Per-mock management API

A mock on the isolated runtime has its own management API, with a documentation page at:

```text
{deployment URL}/__mockforge/docs
```

In **Hosted Mocks**, open the mock's details and press **Open in new tab**. That link includes the mock's management token, which the page needs to load the API description. Treat the link as a secret.

To call the API yourself, copy the management token from the mock's details and send it in a header:

```text
X-MockForge-Management-Token: <token>
```

You need permission to update hosted mocks in the organization to see the token.

## Self-hosted MockForge

The states, quotas and usage counters above exist only in MockForge Cloud. If you run MockForge yourself:

- The admin API is on your own machine, at `localhost:9080` by default. See [Admin UI REST API](../api/admin-ui-rest.md).
- Spec credentials are not enforced unless you set `MOCKFORGE_ENFORCE_AUTH=true`.
- Override rules come from `mockforge.yaml` or the admin API. See [Response Override Rules](../user-guide/http-mocking/custom-responses.md#response-override-rules).
