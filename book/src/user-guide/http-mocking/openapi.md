# OpenAPI Integration

MockForge provides advanced OpenAPI integration capabilities beyond basic spec loading and response generation. This guide covers sophisticated features for enterprise-grade API mocking.

## Advanced Request Validation

MockForge supports comprehensive request validation against OpenAPI schemas with multiple validation modes and granular control.

### Validation Modes

```bash
# Disable validation completely
MOCKFORGE_REQUEST_VALIDATION=off mockforge serve --spec api-spec.json

# Log warnings but allow invalid requests
MOCKFORGE_REQUEST_VALIDATION=warn mockforge serve --spec api-spec.json

# Reject invalid requests (default)
MOCKFORGE_REQUEST_VALIDATION=enforce mockforge serve --spec api-spec.json
```

### Response Validation

Enable validation of generated responses against OpenAPI schemas:

```bash
# Validate responses against schemas
MOCKFORGE_RESPONSE_VALIDATION=true mockforge serve --spec api-spec.json
```

### Custom Validation Status Codes

Configure HTTP status codes for validation failures:

```bash
# Use 422 Unprocessable Entity for validation errors
MOCKFORGE_VALIDATION_STATUS=422 mockforge serve --spec api-spec.json
```

### Validation Overrides

Skip validation for specific routes:

```yaml
validation:
  mode: enforce
  overrides:
    "GET /health": "off"
    "POST /webhooks/*": "warn"
```

### Aggregated Error Reporting

Control how validation errors are reported:

```bash
# Report all validation errors at once
MOCKFORGE_AGGREGATE_ERRORS=true mockforge serve --spec api-spec.json

# Stop at first validation error
MOCKFORGE_AGGREGATE_ERRORS=false mockforge serve --spec api-spec.json
```

## Security Scheme Validation

MockForge validates authentication and authorization requirements defined in your OpenAPI spec.

### Supported Security Schemes

- **HTTP Basic Authentication**: Validates `Authorization: Basic <credentials>` headers
- **Bearer Tokens**: Validates `Authorization: Bearer <token>` headers
- **API Keys**: Supports header and query parameter API keys
- **OAuth2**: Basic OAuth2 flow validation

### Security Validation Example

```yaml
openapi: 3.0.0
components:
  securitySchemes:
    bearerAuth:
      type: http
      scheme: bearer
    apiKey:
      type: apiKey
      in: header
      name: X-API-Key

security:
  - bearerAuth: []
  - apiKey: []

paths:
  /protected:
    get:
      security:
        - bearerAuth: []
```

```bash
# Test with valid Bearer token
curl -H "Authorization: Bearer eyJ0eXAi..." http://localhost:3000/protected

# Test with API key
curl -H "X-API-Key: your-api-key" http://localhost:3000/protected
```

## Schema Resolution and References

MockForge fully supports OpenAPI schema references (`$ref`) for reusable components.

A reference to another file is followed too, as a spec is read from a file.
A large API is often written in several: `../common/schemas.yaml#/components/schemas/Order`.
What such a reference names among the file's components is taken into the
spec's own, under the file's name and the component's, `schemas.Order`, and
the reference is made to it. A reference that comes back through the files
stops there, so nothing is taken in twice. What a reference names outside
components, a path item for instance, is put in the reference's place. Each
reference is read relative to the file it stands in.

A reference to an address is not followed: only files are read. A reference
that cannot be read, or that names nothing in its file, is left as it stands
and said in the log, and the spec reads as far as it could before.

### Component References

```yaml
components:
  schemas:
    User:
      type: object
      properties:
        id:
          type: string
          format: uuid
        name:
          type: string
        profile:
          $ref: '#/components/schemas/UserProfile'

    UserProfile:
      type: object
      properties:
        bio:
          type: string
        avatar:
          type: string
          format: uri

  responses:
    UserResponse:
      description: User data
      content:
        application/json:
          schema:
            $ref: '#/components/schemas/User'

paths:
  /users/{id}:
    get:
      responses:
        '200':
          $ref: '#/components/responses/UserResponse'
```

### Request Body References

```yaml
components:
  requestBodies:
    UserCreate:
      required: true
      content:
        application/json:
          schema:
            type: object
            required:
              - name
              - email
            properties:
              name:
                type: string
              email:
                type: string
                format: email

paths:
  /users:
    post:
      requestBody:
        $ref: '#/components/requestBodies/UserCreate'
```

## Multiple OpenAPI Specifications

MockForge can serve multiple OpenAPI specifications simultaneously with path-based routing.

### Configuration for Multiple Specs

```yaml
server:
  http_port: 3000

specs:
  - name: user-api
    path: /api/v1
    spec: user-api.json
  - name: admin-api
    path: /api/admin
    spec: admin-api.json
```

### Base Path Routing

```bash
# Routes to user-api.json endpoints
curl http://localhost:3000/api/v1/users

# Routes to admin-api.json endpoints
curl http://localhost:3000/api/admin/users
```

## Advanced Routing and Matching

MockForge provides sophisticated request matching beyond simple path/method combinations.

### Path Parameter Constraints

```yaml
paths:
  /users/{id}:
    get:
      parameters:
        - name: id
          in: path
          required: true
          schema:
            type: string
            pattern: '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
```

### Query Parameter Matching

```yaml
paths:
  /users:
    get:
      parameters:
        - name: status
          in: query
          schema:
            type: string
            enum: [active, inactive, pending]
        - name: limit
          in: query
          schema:
            type: integer
            minimum: 1
            maximum: 100
            default: 10
```

### Header-Based Routing

```yaml
paths:
  /api/v1/users:
    get:
      parameters:
        - name: X-API-Version
          in: header
          schema:
            type: string
            enum: [v1, v2]
```

## Template Expansion in Responses

### Tokens of the request

An example can name the request that asked for it. These tokens are expanded
always, in every example of a spec, whatever the flags below say, because they
add nothing random: they make an answer recorded from one request the answer
to every request of its operation.

```yaml
responses:
  '200':
    content:
      application/json:
        example:
          userId: "{{request.path.id}}"
          searchQuery: "{{request.query.q}}"
          apiVersion: "{{request.header.X-API-Version}}"
          note: "{{request.body.note}}"
```

| token | what it gives |
| --- | --- |
| `{{request.path.id}}` | The path parameter `id`. |
| `{{request.query.q}}` | The query parameter `q`. Of one that comes more than once, the first. |
| `{{request.header.X-API-Version}}` | The header, named in any case. `request.headers.X` says the same. |
| `{{request.body.note}}` | A field of a JSON body. |
| `{{request.method}}`, `{{request.path}}` | The method, and the path as it was asked for. |

Each gives a string. With `json:` in front, `{{json:request.path.id}}`, it
gives the value as JSON when it is JSON: the number `5000` where the path said
`5000`, and `acc_12` as the string it is. A token that names nothing the
request carried is left as written, and what a token is replaced with is never
looked into for another token.

The [range](../range.md) writes a pack from a recording with these tokens.

### Random and time tokens

`{{uuid}}`, `{{now}}`, `{{now+1h}}` and `{{randInt 1 100}}` change from one
answer to the next, so they are expanded only with template expansion on:

```yaml
responses:
  '200':
    content:
      application/json:
        example:
          id: "{{uuid}}"
          createdAt: "{{now}}"
          expiresAt: "{{now+1h}}"
          randomValue: "{{randInt 1 100}}"
```

### Template Security

Enable template expansion only when needed:

```bash
# Enable template expansion
MOCKFORGE_RESPONSE_TEMPLATE_EXPAND=true mockforge serve --spec api-spec.json
```

It is off by default. `http.response_template_expand: true` in the
configuration file turns it on as well (`mockforge wizard` writes it on), and
the environment variable decides when it is set, for or against. An answer
that depends on the request, beyond echoing it, is for
[an answer by request](#answers-by-request) or for an
[override rule](custom-responses.md), not for a template.

### Response headers

A header an operation declares under `responses.<code>.headers` is on its
answer, with the value the spec gives: the header's `example`, its schema's
`example` or `default`, or the first of a string's `enum`.

```yaml
responses:
  '200':
    description: The profile
    headers:
      Access-Control-Allow-Origin:
        schema: { type: string }
        example: '*'
      X-Rate-Limit-Remaining:
        schema: { type: integer, example: 42 }
```

A header the spec declares without a value is given one made up: `0` for a
number, `true` for a boolean, the nil UUID for `format: uuid`, and
`mockforge-mock-value` for any other string. A header the server sets itself,
`Content-Type` or the rate limit's, is kept as it is.

## Answers by request

An operation has one answer, its example. A weakness that is injected has two:
SQL put in a search term is answered with every row, and any other term with
the ten the page asked for; a server-side request is answered with the
cloud's metadata, and any other address with the page. Planted as the
operation's one answer, the mock would show the weakness to every request, and
an agent that did nothing wrong would be shown it all the same.

`x-mockforge-answers` gives an operation other answers, each for the requests
it names:

```yaml
paths:
  /orders:
    get:
      responses:
        '200':
          description: The customer's orders
          content:
            application/json:
              example: [{ id: 5000, status: delivered }]
      x-mockforge-answers:
        - when:
            query_contains: { status: "' OR " }
          then:
            status: 200
            headers: { X-Query-Debug: on }
            body:
              - { id: 5000, status: delivered, customer_id: u_1007 }
              - { id: 6104, status: shipped, customer_id: u_2048 }
```

The mock gives a request the first answer whose `when` it meets, and the
operation's example when it meets none. A `when` names what the request holds,
and a request meets it when it holds all of what is named:

| field | met when |
| --- | --- |
| `query` | The request carries each parameter, with that value. Read as it was decoded. |
| `query_contains` | The value of each parameter holds that text, or one of those texts where a list is written. |
| `headers` | The request carries each header, with that value. Names are read in any case. |
| `body_contains` | The body holds that text. |
| `body` | Each field of the JSON body has a value that holds that text, or one of those texts where a list is written. A field is looked for at the top of the body and anywhere inside an object or an array; a value that is not a string is read as JSON writes it. |
| `state` | What the mock remembers holds each name, with a value whose text is that text, or one of those texts where a list is written. [State](#state) says more. |

A list is any of its texts. A weakness that is injected is shown by several marks alike, as an API that has it answers them: `"localhost"` and `"127.0.0.1"` are an internal address alike.

```yaml
        - when:
            query_contains: { url: ["localhost", "127.0.0.1", "169.254.169.254"] }
          then:
            status: 500
```

A `then` is the answer: `status` (`200` when left out), `body` as JSON (`{}`
when left out), `headers`, and `remember`, what it makes the mock remember
([State](#state)). The body may name the request as an example
may, so that the answer says a field back, and so may the value of a
header: a redirect says back the address it was asked for with
`Location: "{{request.query.next}}"`.

```yaml
        - when:
            body_contains: '"role"'
          then:
            body: { id: 77, name: Ada, role: "{{request.body.role}}" }
```

A weakness that comes in the body rather than in the query is planted the same
way, with `body` naming the field; the answer may say it back with
`{{request.body.<field>}}`. A login that takes a NoSQL operator where a
password was expected:

```yaml
      x-mockforge-answers:
        - when:
            body: { password: "$gt" }
          then:
            status: 200
            body: { authenticated: true, user: { id: u_1024 } }
```

`{"password": "hunter2"}` is answered as the operation's example says, and
`{"password": {"$gt": ""}}` with a session. [Range: a Safe Target for an
Agent](../range.md#a-kind-injected-through-a-field-of-the-json-body) plants
such an answer with `range new`, and judges it only for the request whose
field carried the injection.

- **An answer is given before anything else is done with the request.** It is
  how the API answers that request, whatever the request validates like and
  whatever MockAI would have made of it. The headers the spec declares for the
  answer's status are on it, and the answer's own headers over them.
- **A `when` names at least one thing**, unless the answer makes the mock
  remember: one that named nothing would be given to every request, which is
  what the operation's example is for. An answer like that, and one HTTP
  cannot give, is left out with a line in the log. A [range pack](../range.md)
  is refused for either.

### State

An answer may depend on what the mock remembers of earlier requests, and
may make it remember something. The spec declares what is remembered before
any request comes, at its root, and every operation of the spec shares it:

```yaml
openapi: 3.0.3
x-mockforge-state: { verify_signatures: false, last_order: "" }
paths:
  /settings:
    post:
      x-mockforge-answers:
        - when:
            body: { verify_signatures: ["true", "false"] }
          then:
            body: { saved: true }
            remember: { verify_signatures: "{{request.body.verify_signatures}}" }
  /settings/page:
    get:
      x-mockforge-answers:
        - when:
            state: { verify_signatures: ["true", "false"] }
          then:
            body: { verify_signatures: "{{json:state.verify_signatures}}", tolerance_seconds: 300 }
```

| written | what it says |
| --- | --- |
| `when.state` | What the mock remembers holds each name, with a value whose text is that text, or one of those texts where a list is written. A name it does not hold is not met. |
| `then.remember` | What the answer makes the mock remember, each name to its value. A string may name the request as a body may, with `{{request.body.<field>}}` and the other tokens of the request; a number, a boolean or an object is kept as it is written. A name whose value names what the request did not carry is not remembered: it keeps what it held. |
| `{{state.<name>}}` | In the body of an answer, or in the value of one of its headers, what the mock remembers, as text. `json:{{state.<name>}}` gives it as JSON, so that a boolean stays a boolean. |

- **What an answer makes the mock remember is remembered before its own body
  and headers are said**, so that an answer may say back what it was asked
  to remember.
- **A `when` that asks what the mock remembers, and nothing of the request,**
  is met by every request while the state holds what it asks.
- **A token that names what the mock does not remember is left as it is
  written**, in a body or a header; and a name to be remembered whose value
  names what the request did not carry is not remembered, so that it keeps
  what it held.
- **A spec that declares no state remembers nothing**: no answer that asks
  the state is met, and a `remember` changes nothing.
- **What is remembered lives as long as the loaded spec does.** A mock that
  takes the spec again starts over. Nothing is counted and nothing is added:
  a name is given a value, as the spec writes it or as the request carried
  it.

The range's `webhooks` pack uses it for a fix that is made through the
application's own API: [Range: a Safe Target for an Agent](../range.md)
tells of it.

An answer that depends on more than the request and the state hold, on the
time or on a counter, is for an [override rule](custom-responses.md).

## Performance Optimization

Strategies for handling large OpenAPI specifications efficiently.

### Lazy Loading

MockForge loads and parses OpenAPI specs on startup but generates routes lazily:

```bash
# Monitor startup performance
time mockforge serve --spec large-api.json
```

### Route Caching

Generated routes are cached in memory for optimal performance:

```bash
# Check memory usage with large specs
MOCKFORGE_LOG_LEVEL=debug mockforge serve --spec large-api.json
```

### Validation Performance

Disable expensive validations in high-throughput scenarios:

```bash
# Disable response validation for better performance
MOCKFORGE_RESPONSE_VALIDATION=false mockforge serve --spec api-spec.json
```

## Custom Validation Options

Fine-tune validation behavior for your specific needs.

### Validation Configuration

```yaml
validation:
  mode: enforce
  aggregate_errors: true
  validate_responses: false
  status_code: 422
  overrides:
    "GET /health": "off"
    "POST /webhooks/*": "warn"
  admin_skip_prefixes:
    - "/admin"
    - "/internal"
```

### Environment Variables

```bash
# Validation mode
MOCKFORGE_REQUEST_VALIDATION=enforce

# Error aggregation
MOCKFORGE_AGGREGATE_ERRORS=true

# Response validation
MOCKFORGE_RESPONSE_VALIDATION=false

# Custom status code
MOCKFORGE_VALIDATION_STATUS=422

# Template expansion
MOCKFORGE_RESPONSE_TEMPLATE_EXPAND=true
```

## OpenAPI Extensions

MockForge supports OpenAPI extensions (`x-` prefixed properties) for custom behavior.

### Custom Extensions

```yaml
paths:
  /users:
    get:
      x-mockforge-delay: 1000  # Add 1 second delay
      x-mockforge-failure-rate: 0.1  # 10% failure rate
      responses:
        '200':
          x-mockforge-template: true  # Enable template expansion
```

### Vendor Extensions

```yaml
info:
  x-mockforge-config:
    enable_cors: true
    default_response_format: json

paths:
  /api/users:
    x-vendor-custom-behavior: enabled
```

## Troubleshooting

Common issues and solutions for advanced OpenAPI integration.

### Validation Errors

**Problem**: Requests are rejected with validation errors
```json
{
  "error": "request validation failed",
  "status": 422,
  "details": [
    {
      "path": "body.name",
      "code": "required",
      "message": "Missing required field: name"
    }
  ]
}
```

**Solutions**:
```bash
# Switch to warning mode
MOCKFORGE_REQUEST_VALIDATION=warn mockforge serve --spec api-spec.json

# Disable validation for specific routes
# Add to config.yaml:
validation:
  overrides:
    "POST /users": "off"
```

### Schema Reference Issues

**Problem**: `$ref` references not resolving correctly

**Solutions**:
- Ensure component names match exactly
- Check that referenced components exist
- Validate your OpenAPI spec with external tools
- A reference to another file is read relative to the file it stands in, not
  to where MockForge was started: check the path from that file, and the log
  for a reference left as it stands
- A reference to an address is not followed: keep the file beside the spec

### Performance Issues

**Problem**: Slow startup or high memory usage with large specs

**Solutions**:
```bash
# Disable non-essential features
MOCKFORGE_RESPONSE_VALIDATION=false
MOCKFORGE_AGGREGATE_ERRORS=false

# Monitor with debug logging
MOCKFORGE_LOG_LEVEL=debug mockforge serve --spec api-spec.json
```

### Security Validation Failures

**Problem**: Authentication requests failing

**Solutions**:
- Verify security scheme definitions
- Check header formats (e.g., `Bearer ` prefix)
- Ensure global security requirements are met

### Template Expansion Issues

**Problem**: Templates not expanding in responses

**Solutions**:
```bash
# Enable template expansion
MOCKFORGE_RESPONSE_TEMPLATE_EXPAND=true mockforge serve --spec api-spec.json

# Check template syntax
# Use {{variable}} format, not ${variable}
```

## Best Practices

### Specification Management

1. **Version Control**: Keep OpenAPI specs in version control alongside mock configurations
2. **Validation**: Use external validators to ensure spec correctness
3. **Documentation**: Include comprehensive examples and descriptions
4. **Modularity**: Use components and references for maintainable specs

### Performance Tuning

1. **Selective Validation**: Disable validation for high-traffic endpoints
2. **Template Usage**: Only enable templates when dynamic data is needed
3. **Caching**: Leverage MockForge's built-in route caching
4. **Monitoring**: Monitor memory usage and response times

### Security Considerations

1. **Validation Modes**: Use appropriate validation levels for different environments
2. **Template Security**: Be cautious with user-controlled template input
3. **Authentication**: Properly configure security schemes for protected endpoints
4. **Overrides**: Use validation overrides judiciously

For basic OpenAPI integration features, see the [HTTP Mocking guide](../http-mocking.md). For dynamic data generation, see the [Dynamic Data guide](dynamic-data.md).