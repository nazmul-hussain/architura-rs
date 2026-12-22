# Writing an adapter

For whoever connects a system to Architura, person or AI tool. An adapter is a small program, in any language, that gets
log lines and answers with steps. The system itself is not changed.

Complete ones: [examples/adapter.py](../examples/adapter.py), and
[src/demo.rs](../src/demo.rs) (`nova`) for the logs of OpenStack.

## 1. See whether you need one

    architura add my-shop /path/to/app.log --json

This reads a sample, prints what Architura understands and the config it would write, and saves nothing. If every service is understood,
run it again without `--json` and stop here. If only a few kinds of line are missing, `[[rules]]` in
[the config](config.md) are enough. Write an adapter when durations have to be worked out from two lines, when
ids have to be joined, or when the format is far from the usual ones.

## 2. Write it

In `architura.toml`: `adapter = 'python3 -u adapter.py'`. The command runs in the folder of that file.

It gets one JSON object per log line:

    {"ts": 1767225600000, "src": "shop", "text": "[r17] charged card in 82ms", "json": null}

`ts` is the time of the line in milliseconds, `src` the name of the source, `text` the line with keys, tokens and e-mail addresses already
masked, `json` the object if the line is one. For **every** line it prints one line, at once, without buffering:

- `[{...}]` a step or several, in the [standard format](../FORMAT.md);
- `[]` for a line that is understood and says nothing worth showing, such as a health check;
- `null` for a line it does not know. Architura then tries by itself.

Anything for people goes to stderr. If it ends, it is started again.

    {"v": 1, "trace": "r17", "step": "charge", "parent": "order", "block": "payments", "kind": "http", "name": "Charge card", "ms": 82}

Without `at`, a step with `ms` ended when the line was written.

In Rust it can be a function instead: [examples/adapter.rs](../examples/adapter.rs).

## 3. What makes a good map

- **One request, one trace.** Use the request, trace or correlation id. If services do not share one, join them by an order
  number, a job id or whatever both sides log.
- **`parent` is what draws the arrows,** from the block of the parent to the block of the step. A parent may arrive later than its children.
- **Durations from two lines:** remember the time of the first, send the step at the second. Forget what is done: the adapter runs for weeks.
- **Send finished steps, with `ms`.**
- **Names without ids:** `GET /orders/:id`. Every different name is a step of its own in the statistics.
- **Failed means `error`,** with the reason in a few words. An answer of 404 that is normal in your system is not an error.
- **Do not guess.** If the logs do not say how long something took, leave the step out or send `"ms": 0`, and tell the owner which line would help.

## 4. Check it

    python3 -u adapter.py < sample.jsonl      # by hand
    architura                                 # then open the system

Take one request, find its lines in the log, and compare: the same steps, the same order, the same times. Do that for a slow one and a
failed one too. For steps that are written to a log, `architura check app.log` says whether they are right.

## 5. Keep it safe

- Read the logs with an account that can only read. Keep keys in the environment: `'$NAME'` in the config.
- What is in a log line can be seen on the page. Leave personal data out of `name`, `detail` and `error`.
- Architura listens on its own machine only. From elsewhere: `ssh -L 4780:localhost:4780 my-server`.
