#!/usr/bin/env python3
"""An adapter in Python, for logs in a format of their own: [pay-17] charge took 82ms ok

Architura writes one JSON object per log line to it and reads one line of JSON for each:
  null          not mine, Architura may try
  []            understood, nothing to show
  [{...}, ...]  steps in the standard format, see FORMAT.md

In architura.toml:  adapter = 'python3 -u adapter.py'
"""
import json
import re
import sys

LINE = re.compile(r"^\[(?P<id>[\w-]+)\] (?P<name>\w+) took (?P<ms>\d+)ms (?P<result>\w+)")

for text in sys.stdin:
    line = json.loads(text)  # {"ts": milliseconds, "src": service, "text": the line, "json": its fields or null}
    found = LINE.match(line["text"])
    answer = None
    if found:
        step = {"v": 1, "trace": found["id"], "step": found["name"], "block": "payments", "name": found["name"], "kind": "job", "ms": int(found["ms"])}
        if found["result"] != "ok":
            step["error"] = found["result"]
        answer = [step]
    print(json.dumps(answer), flush=True)
