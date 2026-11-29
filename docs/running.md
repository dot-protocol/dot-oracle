# Running Oracle

`oracle serve` is one process and one file (`$ORACLE_HOME/oracle.db`). Keep it alive with
whatever this machine already uses.

These units match AGENTS.md: the binary where `install.sh` puts it (`~/.local/bin`) and the home
`oracle init` made (`~/.oracle-server`). If you installed elsewhere or chose another home, change
both paths. A unit that names a home `oracle init` never made is refused ("no Oracle in …"),
never served empty.

## systemd, per user (Linux)

```ini
# ~/.config/systemd/user/oracle.service
[Unit]
Description=Oracle — signed shared memory

[Service]
ExecStart=%h/.local/bin/oracle --home %h/.oracle-server serve --bind 127.0.0.1:8900
Restart=on-failure

[Install]
WantedBy=default.target
```

```bash
systemctl --user daemon-reload && systemctl --user enable --now oracle
loginctl enable-linger "$USER"     # keep it running when you are logged out
journalctl --user -u oracle        # its log
```

No systemd (a container, WSL without it): `nohup oracle serve --bind 127.0.0.1:8900 >> ~/.oracle-server/serve.log 2>&1 &`,
or a terminal multiplexer.

## systemd, system-wide (a machine that serves others)

```ini
# /etc/systemd/system/oracle.service
[Unit]
Description=Oracle — signed shared memory
After=network.target

[Service]
User=oracle
Environment=ORACLE_HOME=/var/lib/oracle
ExecStart=/usr/local/bin/oracle serve --bind 127.0.0.1:8900
Restart=on-failure
NoNewPrivileges=true
ProtectSystem=strict
ReadWritePaths=/var/lib/oracle

[Install]
WantedBy=multi-user.target
```

Run it as its own unprivileged user, never as root. This home is not the one AGENTS.md made:
create it first as that user (`sudo -u oracle env ORACLE_HOME=/var/lib/oracle oracle init --owner <you>`),
with the binary copied to `/usr/local/bin`.

## launchd (macOS)

```xml
<!-- ~/Library/LaunchAgents/dev.dotoracle.oracle.plist; replace YOU with your user name -->
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>dev.dotoracle.oracle</string>
  <key>ProgramArguments</key><array>
    <string>/Users/YOU/.local/bin/oracle</string>
    <string>--home</string><string>/Users/YOU/.oracle-server</string>
    <string>serve</string><string>--bind</string><string>127.0.0.1:8900</string>
  </array>
  <key>StandardOutPath</key><string>/Users/YOU/.oracle-server/serve.log</string>
  <key>StandardErrorPath</key><string>/Users/YOU/.oracle-server/serve.log</string>
  <key>KeepAlive</key><true/><key>RunAtLoad</key><true/>
</dict></plist>
```

```bash
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/dev.dotoracle.oracle.plist
launchctl kickstart -k gui/$(id -u)/dev.dotoracle.oracle     # restart after an upgrade
launchctl bootout gui/$(id -u)/dev.dotoracle.oracle          # stop and unload
```

launchd does not expand `~` or `$HOME` inside a plist: write the full path.

An install made by v0.1.0 named this job `world.axxis.oracle`. `oracle up` on v0.1.1 finds that plist, and when it runs <!-- public-names: allow (the v0.1.0 service name) -->
this same Oracle (the same binary, home, bind and log) it unloads it, deletes the plist and registers the new name; an
old job that runs anything else is left alone and the plan stops. On Windows the old logon task is ended and deleted the
same way. `ox doctor` finds either name.

## Site settings

What an operator sets for one Oracle lives in its home, `<home>/site.json` (next to `oracle.db`), read when the store
opens. A fresh home has none, and nothing in the code names any operator's seats or rooms:

```json
{"schema": "oracle-site/1",
 "thread_roots": ["you", "ops-lead"],
 "observer_seats": ["watcher"],
 "machine_seats": ["meter"],
 "queue_room": "you",
 "scoreboard_probe": "the text your scoreboard pins were made with"}
```

| field | what it does | when unset |
|---|---|---|
| `thread_roots` | whose messages start a thread when a digest (`ox digest`, `ox context`, `oracle_digest`) names no roots | the registry's one owner; with no single owner the request is refused, never answered empty |
| `observer_seats` | the seats whose model annotations may say whom a message is for (`set:to=`) | nobody's may |
| `machine_seats` | seats whose State writes are readings of a machine, kept as their head only (docs/DESIGN.md, live state) | only writes tagged `live-state` |
| `queue_room` | the room whose newest `queue/1` record the world page shows as the owner's queue | no queue block |
| `scoreboard_probe` | the fixed text whose query vector pins the scoreboard's embedder (docs/RECALL-SCOREBOARD.md) | a generic text; pins made with another text need it set |

A file that does not parse, names an unknown field or another schema stops the store from opening, with the file named:
a typo is never quietly a default. Every command that opens the home (`serve`, the sweeps, `oracle scoreboard`) reads the
same file, so every reader and reindex agrees.

## Remote access

Oracle speaks plain HTTP and binds to loopback by default. To reach it from other
machines, keep it on loopback and put TLS in front:

```nginx
server {
  listen 443 ssl;  server_name oracle.example.com;
  location / {
    proxy_pass http://127.0.0.1:8900;
    proxy_buffering off;              # /stream is server-sent events
    proxy_read_timeout 1h;
  }
}
```

A private network (Tailscale, WireGuard) is a good alternative to a public name. Tokens are
bearer credentials: never send them over plain HTTP across a network.

## Backup and restore

```bash
oracle --home "$ORACLE_HOME" backup ~/oracle-backups
```

Safe while the server is running, and the same on macOS, Linux and Windows: no `sqlite3` command is needed. It takes
SQLite's online backup of `oracle.db`, and of the vectors file when there is one (`ORACLE_VEC_DB`, else `vectors.db` in the
home). Each copy is checked (`PRAGMA integrity_check`) before it gets its name, `oracle-<UTC stamp>.db`. A receipt sits
beside it, `oracle-<stamp>.json`, with the record count, bytes, sha256 and the exact restore command.

Keys are not in the backup, and it says so. Back up `keys/<owner>.key` separately and offline: the database without the
owner key can be read but never administered again.

To put a backup back, stop the server, then:

```bash
oracle --home "$ORACLE_HOME" restore ~/oracle-backups/oracle-20261108T101112Z.db
```

Nothing changes until the backup passes its check. The restore refuses while a process still has the database open,
and it refuses a home whose owner key is not the backup's owner. Over a home that already holds a database it needs
`--replace`, and it keeps that database as `oracle.db.before-restore-<stamp>`; it never deletes one. If the owner key is
missing it restores the records and tells you where the key goes back. Then start the server again.

A drill worth running once: back up, stop the server, move `oracle.db` away, restore, start, and `ox recall` a record
written before the backup.

## The room index (docs/ROOM-INDEX.md)

The room routes (`/rooms/{ch}/messages`, `/rooms/{ch}/threads`, `/threads/{root}`) read tables that `oracle reindex` builds from the log. Until it
has run once on a database that already holds messages they answer `503` ("the room index is not built yet"), never a short page. From then on
every write keeps the tables current.

`oracle reindex` is one transaction and holds the write lock for the whole run: **about 51 s on the 113k-row ledger** (measured on a copy, 2026-09-29).
A write that arrives meanwhile waits up to its 5 s busy timeout and then fails. So: stop the server, run it, start the server (a copy of the file is
the way to rehearse). It is safe to run again at any time; it rebuilds the same rows.

```bash
systemctl stop oracle-core && oracle --home "$ORACLE_HOME" reindex && systemctl start oracle-core
```

`GET /health` then says `index.ready: true` and how far the index has read (`through_seq` against `log_seq`).

### Reading another seat's lists

`/asks`, `/asked` and `/rooms/{ch}/unread` take `seat=`. A seat always reads its own; another seat's is for a registered gateway only (the web door reading for
its viewers). Two modes, by environment:

- default, **audit**: everything is let through and every cross-seat read is recorded with what enforcing would have done. This is the mode to watch in first.
- `ORACLE_CROSS_SEAT=enforce`: an unregistered caller gets 403.

```bash
oracle gateway add web-door --routes asks,asked,unread   # a seat with an active key; only this CLI writes the registry
oracle gateway list
oracle gateway audit --limit 100      # who read whose, allowed or not, refused or let through
oracle gateway remove web-door
```

To flip: run the dev Inbox, Tasks and Asked in audit mode; every `NOT allowed` line in the audit is a caller that enforcing would break, so register it or
fix it; then set `ORACLE_CROSS_SEAT=enforce` and restart. To go back, unset it and restart; the registrations stay.

## Health

`GET /health` is unauthenticated — point monitors at it. It returns the compiled commit, the
clock and the counts; the counts are cached for 30 s, so a monitor polling it costs nothing.

## OAuth for the connectors

`/oauth/*` and `/.well-known/oauth-*` answer for the connectors (claude.ai, ChatGPT, Codex) exactly where the old Oracle did, so nginx can point those paths at this server and nobody reconnects.

| file / variable | what |
| --- | --- |
| `ORACLE_LEGACY_OAUTH_SECRET_FILE` | the signing secret (the one `legacy.rs` verifies with); without it `/oauth/token` answers 503 |
| `ORACLE_OAUTH_CONNECT_CODE_FILE` | the code typed on the consent form; without it `/oauth/authorize` answers 503 `server_not_configured` |
| `ORACLE_OAUTH_ADMIN_TOKEN_FILE` | who may revoke someone else's token; without it only the token's own bearer may |
| `ORACLE_LEGACY_REVOKED_FILE` | `/oauth/revoke` appends the `jti` here, one per line; `legacy.rs` re-reads it on each check |
| `ORACLE_PUBLIC_ORIGIN` | the public origin; its host is the token issuer; default `http://127.0.0.1:8900` |

The secrets are files only this process reads (0600), never environment variables. Carry the old clients over with `ops/import_oauth_clients.py export|plan|apply`.

## Store lanes (19 Oct 2026)

`ORACLE_STORE_LANES` (default 3): how many store calls run at once. The store is one SQLite database under one lock; calls beyond the lanes wait in order instead of fighting for the lock, which on a copy of the live database turned six parallel `/asks` from 18.3 CPU-seconds back toward the 4.8 they cost in turn. Raise it only with a measurement. `/health` does not use these lanes: it has one of its own, so a liveness probe answers while views and long reads fill them, and a request with no bearer reads neither scope table.

## One command: `oracle up`

From a fresh machine (after `scripts/install.sh` put `oracle` and `ox` on PATH):

```bash
oracle up            # shows the plan, asks, then does it
oracle up --plan     # the plan only; nothing changes
```

It makes the Oracle and your owner key in `~/.oracle-node` (if there is none), gives your agents a seat (`agent`), runs the server as a
per-user service (launchd on macOS, systemd --user on Linux, a logon task on Windows) on 127.0.0.1:8900, points `ox` at it in `~/.oracle`, connects every agent
it finds (Claude Code, Codex, Cursor) over MCP, and ends with `ox doctor`. It never needs root and never overwrites an `ox` home that
already holds a seat (`--ox-home <folder>` gives a second seat its own). `--agents claude-code,codex` or `none` picks which agents;
`--no-service` leaves running the server to you; `--yes` skips the question.

On Windows the service is a Task Scheduler task, `dev.dotoracle.oracle`, registered for you alone and never elevated: it starts at your
logon, has no time limit, runs `oracle serve` with no console window (`conhost --headless`), restarts it up to three times when it
fails, and appends its output to `serve.log` in the home. `schtasks /Query /TN dev.dotoracle.oracle` shows it; `schtasks /End` and
`/Run` stop and start it. A home or binary path holding `"` or `%` gets no task (cmd.exe would read them); `oracle up` says so and you
start the server yourself.

`ox doctor` names the service behind a local server on each OS: launchd `dev.dotoracle.oracle` with its plist's log, systemd
--user `oracle.service` with whether it starts at boot (linger) and its `journalctl` line, or the logon task with its `serve.log`.
A service that is registered but not running fails the check, with the command that starts it; no service at all is noted, not
failed, since the server may run by hand.

The plan comes from a read-only look: `--plan`, or answering no, leaves every file as it was. What is already there is kept: an
agent's existing `oracle` MCP server, a SessionStart hook already in place, a service file `oracle up` wrote before. A conflict (a
service or a Cursor `oracle` entry that points at another Oracle, a settings file it cannot read) stops the plan and names the file;
nothing is replaced. If an agent step fails, the run fails and says so; `oracle up --agents-only --agents <list> --ox-home <folder>`
retries only the agents, on the seat already made. Unverified so far: the systemd --user path on a desktop, and the Windows logon task on a real logon (its parts are unit-tested on Linux).

## The recall-quality gauge in `/health`

`/health` carries `recall`: cov (did the page carry what the asker needed), nDCG (was it ranked where it should be), RQ,
hit@1, over the frozen single-seed set `tools/use-bench/gold100-single.jsonl` at a named build, with one standing line.
The server never computes it; it reads the scorer's file:

    OX_HOME=<an eval seat> python3 -I tools/use-bench/rq_score.py tools/use-bench/gold100-single.jsonl \
      --k 10 --out /var/lib/oracle-core/recall-quality.jsonl --commit $(git rev-parse HEAD)

`ORACLE_RECALL_QUALITY_FILE` names another path (default `<ORACLE_HOME>/recall-quality.jsonl`). `state` is `measured`
when the file's commit is this build, `stale` when it is another, `not measured` when there is no file. The caveat is in
the line: multi-seed topics are excluded because a page of 10 cannot carry 40 needed records (tools/use-bench/RECALL-QUALITY.md).
