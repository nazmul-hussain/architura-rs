# The Architura format, version 1

One log line for one piece of work. Any language and any logger can write it, no library is needed, and
Architura draws the map from it without any configuration.

```json
{"architura":{"trace":"r-81f3","name":"POST /orders","ms":212}}
```

That is all that is required: **which request**, **what was done**, **how long it took**.

Already on OpenTelemetry? Stay there: Architura reads it as it is, and it can say more than this format.

## Where to write it

Under the key `architura`, so that it never clashes with fields you already have.

In a JSON log, beside your own fields:

```json
{"level":"info","msg":"order saved","architura":{"trace":"r-81f3","block":"database","kind":"db","name":"INSERT orders","ms":4.1}}
```

In a text log, as the last thing on the line:

```text
2026-12-22 10:00:00 INFO order saved architura={"trace":"r-81f3","block":"database","kind":"db","name":"INSERT orders","ms":4.1}
```

Without a log, send it to `POST http://localhost:4780/steps` as `application/json`, one object or a list. `block` is
required there. The answer names what was refused, and why.

Write the line when the work has **ended**. One step is one line; do not break the JSON over several.

## Fields

| Field | Required | Meaning |
|---|---|---|
| `trace` | yes | The request this belongs to. The same in every service that works on it |
| `name` | yes | What was done, in the same words every time: `GET /orders/:id`, not `GET /orders/1842` |
| `ms` | yes | How long it took, in milliseconds |
| `block` | | Where it was done: a service, a database, a queue. Default: the service that wrote the line |
| `kind` | | `server`, `http`, `db`, `cache`, `queue`, `job`, `ai` or `default` |
| `error` | | Why it failed, in a few words. Its presence means the step failed |
| `status` | | `ok`, `error` or `cancelled`. Default: `ok`, or `error` when there is an `error` |
| `detail` | | One more fact, such as `HTTP 201` |
| `at` | | When it began: ISO 8601, or milliseconds since 1970. Default: the time of the line, less `ms` |
| `step`, `parent` | | Ids that say which step caused which |
| `event` | | `start` or `end`, to report a step twice |
| `v` | | Version of the format. Default: `1` |

Other fields are ignored. The exact definition is [schema/step.v1.schema.json](schema/step.v1.schema.json), a JSON Schema.

## Three levels: start with the first

**1. Basic.** `trace`, `name`, `ms`. Steps of one trace are put inside each other by their times. Good
for most systems. Two calls made at the same moment can be placed wrongly.

**2. Exact.** Add `step` and `parent`. Nothing is concluded from times any more.

```json
{"architura":{"trace":"r-81f3","step":"2","parent":"1","block":"database","kind":"db","name":"INSERT orders","ms":4.1}}
{"architura":{"trace":"r-81f3","step":"1","name":"POST /orders","kind":"server","ms":212}}
```

**3. Live.** Report the start as well, to see a step while it runs. `step` is then required, and `ms` is not.

```json
{"architura":{"event":"start","trace":"r-81f3","step":"1","name":"POST /orders","kind":"server"}}
{"architura":{"event":"end","trace":"r-81f3","step":"1"}}
```

## One trace through several services

The first service makes the id, and every call to another service carries it. Use the W3C header:

```text
traceparent: 00-<trace: 32 hex digits>-<step: 16 hex digits>-01
```

The service that is called uses that trace, and that step as its `parent`. If you already pass a request
id such as `X-Request-Id`, use that as `trace`: it is enough for level 1. Lines in your usual log format
with the same request id are then joined to the same request.

## Examples

Python:

```python
import json, time

start = time.perf_counter()
save(order)
print(json.dumps({"architura": {"trace": request_id, "block": "database", "kind": "db",
                                "name": "INSERT orders", "ms": round((time.perf_counter() - start) * 1000, 1)}}), flush=True)
```

Node:

```js
const start = performance.now();
await save(order);
console.log(JSON.stringify({ architura: { trace: requestId, block: "database", kind: "db", name: "INSERT orders", ms: performance.now() - start } }));
```

Shell:

```sh
echo '{"architura":{"trace":"backup-7","name":"Nightly backup","kind":"job","ms":5300}}'
```

## Rules

- **Never log secrets or personal data** in `name`, `detail` or `error`. Architura masks common keys, tokens and
  e-mail addresses, but it cannot know them all, and your log keeps what you wrote.
- Keep ids out of `name`; put them in `detail` if you need them.
- A reader must ignore fields it does not know. A step that breaks a rule is left out, and the rest of the log is read.
- Fields may be added to version 1. A change that breaks readers gets a new `v`.

## Check your log

```sh
architura check app.log
my-app | architura check -
```

It lists every wrong line with the reason and ends with exit code 1 if there is one, so it can run in CI.
