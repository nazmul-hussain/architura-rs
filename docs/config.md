# The config of a system

Every system has a folder in `~/.architura/systems/` (or where `--home` or `ARCHITURA_HOME` says) with
`architura.toml`. The first page, `architura connect` and `architura add` write it. Everything but `name` is optional.
While Architura runs, a change is in effect within a second. A key it does not know is an error, so a typing mistake is
not overlooked; `architura try <id>` shows it, and what the logs then give.

The config can stay with the project instead, beside its code and adapter: `architura add my-shop ./architura.toml`, or
`architura connect` in that folder. The system's own file then only says where it is:

```toml
name = 'My shop'
use = '/home/me/shop/architura.toml'   # everything else is read from there; paths in it are relative to it
```

Beside `use`, only `name`, `hours`, `keep_days` and `[[logs]]` may be added.

```toml
name = 'My shop'
keep_days = 30          # past days on disk; 0 saves none
hours = 24              # how far back the logs are read at the start; the first time it is at least 7 days
adapter = 'python3 -u adapter.py'      # docs/adapter.md
routes = ['/print/:slug']              # names in paths that belong together

[[logs]]                # as many as needed
from = '/var/log/shop.log'
as = 'shop'             # the name of the service

[[logs]]
from = 'loki:http://localhost:3100'
query = '{app="shop"}'
headers = { authorization = '$LOKI_AUTH' }     # $NAME is taken from the environment

[[logs]]
from = 'elastic:https://localhost:9200'
index = 'logs-*'
api_key = '$ES_API_KEY'

[[proxies]]             # for a service that logs nothing: use port 8080 instead of 3000
listen = 8080
to = 'http://localhost:3000'
as = 'shop'

[[rules]]               # for log lines in a format of your own
match = '^PAY (?<name>\w+) took (?<ms>\d+) result=(?<status>\d+)'
from = 'payments'       # only lines of this service

[[rules]]
match = 'PAY declined after (?<ms>\d+)'
from = 'payments'
name = 'POST /charges'  # a fixed value
status = 402            # a fixed status; error = 'declined' marks a failure without one

[[rules]]
match = 'heartbeat'
skip = true

[alias]                 # the same block under two names
'localhost:8010' = 'model-gateway'

[nodes.shop]            # can be set on the page too
name = 'Shop API'
role = 'takes orders'

[limits]                # green up to good, red from bad, in milliseconds
shop = { good = 100, bad = 800 }       # one block
db = { good = 30, bad = 300 }          # one kind of step: db, cache, queue, ai, http, server, job, default
request = { good = 500, bad = 3000 }   # the whole request
```

## Where logs can be

| `from` | How it is read |
|---|---|
| `/var/log/app.log` | looked at every 200 ms; a rotated file is followed |
| `docker:api`, `compose:my-shop` | `docker logs -f`; new containers of a project are found |
| `k8s:deploy/shop`, `k8s:prod:deploy/shop` | `kubectl logs -f` |
| `journal:nginx` | `journalctl -f` |
| `ssh:user@server:/var/log/app.log` | `ssh ... tail -F`, with your keys |
| `loki:http://...`, `elastic:http://...` | asked every second for what is new |
| `run:any command` | what it prints; only here and in the terminal, not on the page |

Files, Docker, Loki and Elasticsearch also give what was logged before. The other commands start now.

## Rules

Named groups say what is what: `block`, `to`, `name`, `method`, `path`, `status`, `ms`, `seconds`, `error`, `trace`. The same names
outside `match`, such as `block = 'payments'` or `status = 402`, set a fixed value; so do `kind` and `type` (`called`, `job` or `link`). Lookahead and backreferences are not supported.

## Files

```text
~/.architura/
  users.jsonl                    accounts: names and salted hashes, never passwords
  systems/my-shop/
    architura.toml
    architura.look.json          what was changed in the Customize tab
    days/2026-01-31.log          the requests of a day, one per line
  removed/                       systems you removed; delete them when you like
```
