# Changelog

## 0.2.0

- One line to give an AI tool, at the top of the README, and a full guide for it: `architura guide` prints the same
  guide for the version that is installed.
- `architura try <system>` reads the logs once and prints the latest, slowest and failed requests as trees of steps;
  `--json` adds the log lines each request was made of. To check a config without a browser.
- A project can keep its own `architura.toml`, beside its code and adapter: `architura add <name> ./architura.toml`,
  or `architura connect` in its folder. The system then names it with `use = '...'`.
- A change to a config is in effect within a second, without a restart. Systems added or removed in the terminal
  appear on, and leave, the running page.
- Rules can set a fixed `status` (`status = 402`) and `error`.
- A removed system's folder is never made again, and a mistyped system name gets a suggestion.
- Four animations at the top of the README, recorded on the logs of a shop in Docker Compose.

## 0.1.0

First version in Rust, written from scratch with the standard library only.

- Live map of a system from its logs: files, Docker, Kubernetes, journald, SSH, Loki, Elasticsearch, any command, HTTP.
- Several systems in one Architura, created and chosen on the first page.
- Accounts, kept in a small database of its own.
- Past days: any range of time from the first day on.
- `connect`, `check`, `demo`, adapters in any language, a proxy for services without logs.
- `architura::client` to name the steps of a Rust program.
