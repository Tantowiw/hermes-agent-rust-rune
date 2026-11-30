# REST yang dipanggil app Electron ke gateway

Peta untuk klien Rune: endpoint HTTP yang dipanggil app Electron (`apps/desktop`) ke gateway, cara
autentikasinya pada koneksi lokal, dan siapa yang memilih profil. Diambil dari kode per
2026-11-30 (rev `6f17ead4ee`). WebSocket JSON-RPC tidak termasuk.

Implementasi Rust: `hermes_gateway::rest` (aturan tiket, retry, pembacaan respons) dan
`hermes_native` `http.rs` (pengiriman). Uji terhadap gateway sungguhan: `spikes/gate` bin `f1-rest`.

## Autentikasi pada gateway lokal

Sumber: `hermes_cli/dashboard_auth/native_http.py`, `gateway-ssh-clients.md` § Profiles,
`electron/local-gateway.ts` (`nativeGatewayHttpHeaders`, `nativeGrantPurpose`, `nativeGrantRoute`).

- Header `X-Hermes-Gateway-Ticket: <tiket>`, **tanpa** header `Origin` (Origin apa pun, termasuk
  kosong, membuat permintaan ditolak 401). Peer harus loopback.
- Satu tiket = satu permintaan, TTL 30 detik, terikat ke satu profil dan satu instance gateway.
  Tiket baru untuk **setiap permintaan dan setiap retry** (`fetchJson` mencetak tiket di dalam
  `withRetry`). Tiket dipakai ulang → `401`.
- Tiket dicetak lewat kanal `hermes gateway tickets --serve --json` (Electron memakai control
  socket `gateway.sock` langsung; hasilnya sama).

| Permintaan | Purpose | Profil tiket |
|---|---|---|
| `POST /api/profiles` | `native-profile-create` | profil peluncur |
| `PATCH`/`DELETE /api/profiles/<name>` (satu segmen, bukan koleksi untuk method itu) | `native-profile-registry` | `<name>` |
| `/api/profiles/<name>/...` | `native-http` | `<name>` |
| `GET /api/profiles/sessions/sidebar?recents_profile=<name>` | `native-http` | `<name>` |
| `?profile=<name>` (nilai pertama), lalu body JSON `profile` | `native-http` | `<name>` |
| tanpa selektor, kosong, atau `current` | `native-http` | profil peluncur |

Koleksi `/api/profiles/<suffix>` bergantung method (`PROFILE_COLLECTION_ROUTES`, sama di
`native_http.py` dan `profile-routes.ts`): `active` (GET, POST), `import` (POST), `projects/tree`
(GET), `sessions` (GET), `sessions/pull-requests` (POST), `sessions/sidebar` (GET). Method lain pada
path itu berarti profil bernama `active`, `import`, dst. Nama profil divalidasi
`^[A-Za-z0-9][A-Za-z0-9._-]*$` sebelum tiket dicetak.

Jawaban gateway:
- `401 {"detail":"Unauthorized"}`: tiket ditolak (sudah dipakai, kedaluwarsa, purpose salah,
  profil tidak dilayani, gateway sedang drain kecuali bacaan restart-wait, ada `Origin`).
  Juga sesaat setelah profil dibuat/diganti nama/dihapus (gateway memindai ulang): coba lagi.
- `403 {"detail":"profile_scope_mismatch"}`: permintaan memilih profil lain dari tiketnya, atau
  tiket `native-http` dipakai untuk membuat/memindah/menghapus profil.
- Penolakan cetak tiket (`tickets --serve`): `invalid_request`, `unsupported_purpose`,
  `unknown_profile`, `profile_not_served`, `ticket_unavailable` (tutup kanal, attach lagi).

## Transport (`electron/api-transport.ts`, `main.ts` `fetchJson`)

- Retry maks 2 kali, jeda 200 ms lalu 400 ms (`min(200·2^n, 2000)`).
- GET/HEAD/OPTIONS: retry pada error transport sementara. POST/PUT/PATCH/DELETE: retry hanya bila
  permintaan terbukti belum sampai (koneksi gagal dibuka, atau error sebelum body dikirim).
- Status HTTP tidak pernah di-retry oleh transport (`401/403` → login ulang/izin).
- Timeout default 30 s (`DEFAULT_FETCH_TIMEOUT_MS`), bisa diganti per permintaan.
- Redirect tidak diikuti; 3xx adalah error. Body 2xx berupa HTML → "endpoint likely missing".
  Body kosong → `null`. Selalu mengirim `Content-Type: application/json`.
- Cetak tiket gagal karena kanal/owner basi → lupakan descriptor, `ensure` lagi, coba sekali lagi
  (`redialLocalGateway`). Belum ada yang terkirim, jadi aman untuk semua verb.

Di Rust: `RestError::{NotReady, InvalidRequest, Ticket, Status, Redirected, Html, InvalidJson,
Transport}`; driver mengelompokkan kegagalan sebagai `HttpFailure::{Unreachable, Dropped, TimedOut,
Other}` (Unreachable = boleh retry untuk semua verb; Dropped = hanya idempoten; TimedOut dan Other
termasuk TLS = tidak pernah).

## Perilaku khusus di main process Electron yang belum di-port

Ini lapisan di atas transport, dibutuhkan saat layar terkait dibangun (Fase 2a+):

1. **Fan-out per profil** (`fetchJsonForBackend`, `main.ts` ~14692). Tiket native hanya satu
   profil dan gateway menolak `all`, jadi permintaan "semua profil" dipecah: `GET /api/profiles`,
   lalu satu permintaan per profil, digabung di klien:
   - `GET /api/profiles/sessions` tanpa `profile` atau `profile=all`;
   - `GET /api/profiles/sessions/sidebar` tanpa `recents_profile` atau `=all`;
   - `GET /api/profiles/projects/tree`, `POST /api/profiles/sessions/pull-requests`,
     `GET /api/cron/jobs` tanpa `profile` atau `profile=all`.
   (`electron/profile-session-routing.ts`.)
2. **Profil ambient**: renderer menyetel `request.profile`; main menambahkan `?profile=` untuk rute
   yang bisa di-scope (`LOCAL_PRIMARY_SCOPED_ROUTES`, `electron/connection-config.ts:711`, plus
   keluarga `/api/actions/*`, GET `/api/sessions*`, `/api/tools*`, `/api/webhooks*`, `/api/ops/*`).
   Rute `/api/profiles*` tidak pernah diberi profil ambient.
3. **404 yang diharapkan** dikembalikan sebagai nilai sentinel, bukan error yang dicatat.
4. **Hapus/ganti nama profil** memegang gerbang penghapusan dan menghentikan backend per profil
   (khusus arsitektur pool Electron; klien Rune memakai satu gateway host).
5. **Unggah** satu file multipart (kanban attachment). Belum ada di `RestRequest` (hanya JSON).
6. **Unduhan** (`/api/fs/download`, `/api/ops/backup/download`) di-stream ke disk dengan tiket yang
   sama per permintaan, tanpa mengikuti redirect. Belum di-port.

## Endpoint per area

`P` = nama profil di path, `Q` = `?profile=`, `RQ` = `recents_profile=`, `B` = body `profile`,
`A` = profil ambient dari main (lihat butir 2), `—` = tanpa profil. Router: `hermes_cli/web_routers/`.

### Profil (`profiles.py`)

| Method | Path | Profil |
|---|---|---|
| GET | `/api/profiles`, `/api/profiles/active` | — |
| POST | `/api/profiles` (`{name, clone_from?, clone_all?, ...}`) | — (create) |
| PATCH | `/api/profiles/{name}` (`{new_name}`) | P (registry) |
| DELETE | `/api/profiles/{name}` | P (registry) |
| GET/PUT | `/api/profiles/{name}/soul` | P |
| GET | `/api/profiles/{name}/setup-command` | P |
| POST | `/api/profiles/{name}/export`, `/api/profiles/import` | P / — |
| GET | `/api/profiles/projects/tree?preview_limit=` | fan-out |

### Sesi (`sessions.py`, `profiles.py`)

| Method | Path | Profil |
|---|---|---|
| GET | `/api/sessions` | A |
| GET | `/api/profiles/sessions?limit&offset&min_messages&archived&order&profile` | Q / fan-out |
| GET | `/api/profiles/sessions/sidebar?recents_profile&recents_limit&cron_limit&messaging_limit` | RQ / fan-out |
| POST | `/api/profiles/sessions/pull-requests` `{ids}` | fan-out |
| GET | `/api/sessions/search?q`, `/api/sessions/{id}`, `/messages`, `/messages/around`, `/timeline`, `/mutation-snapshot` | Q |
| PATCH | `/api/sessions/{id}` (title, archived, pinned, unread, hidden, revisi) | B |
| DELETE | `/api/sessions/{id}?profile&<identitas>` | Q |
| POST | `/api/sessions/owner-backfill` | B |

### Konfigurasi, model, provider (`config_env.py`, `models.py`, `oauth.py`, `delegation.py`, `ops.py`, `status.py`, `memory_providers.py`, `webapp_access.py`)

| Method | Path | Profil |
|---|---|---|
| GET/PUT | `/api/config`, GET `/api/config/defaults`, `/api/config/schema` | A |
| GET/PUT/DELETE | `/api/env`, POST `/api/env/reveal` | A (body berisi rahasia) |
| POST | `/api/providers/validate`; GET/POST `/api/providers/custom-endpoints`; `/validate`, `/{id}/activate`, DELETE `/{id}` | A |
| GET/DELETE/POST | `/api/providers/oauth`, `/{p}`, `/{p}/start`, `/{p}/submit`, GET `/{p}/poll/{s}`, `/nous/handoff`, DELETE `/sessions/{s}` | A |
| GET/POST/PUT | `/api/model/info`, `/options`, `/recommended-default`, `/set`, `/auxiliary`, `/moa` | A |
| GET | `/api/analytics/usage?days=` | A |
| GET/PUT | `/api/delegation/routing`, `/backend`, `/backends/model_map`, `/backends/profile_routes` | A |
| GET/POST/PUT | `/api/memory`, `/api/memory/reset`, `/api/memory/providers/{p}/config`, `/oauth/start`, `/oauth/status` | A |
| GET/PUT/POST | `/api/curator`, `/api/curator/paused`, `/api/curator/run`, GET `/api/logs` | A |
| GET/POST | `/api/webapp-access/status`, `/start`, `/stop`, `/restart` | A |

### Tools, MCP, model lokal (`tools.py`, `mcp.py`, `local_models.py`)

| Method | Path | Profil |
|---|---|---|
| GET/PUT/POST | `/api/tools/toolsets`, `/{name}`, `/{name}/config`, `/{name}/models`, `/{name}/model`, `/{name}/provider`, `/{name}/post-setup` | A |
| GET/PUT/POST | `/api/tools/terminal/backends`, `/backend`, `/api/tools/computer-use/status`, `/permissions/grant` | A |
| GET/PUT/POST | `/api/mcp/servers`, `/{name}/test`, `/{name}/enabled`, `/api/mcp/catalog`, `/catalog/install` | A |
| GET/POST/DELETE | `/api/local-models/*` (status, hardware, catalog, jobs, search, runtime/install, quickstart, download\*, eject, server, sideload, activate, models/{id}) | A |

### Cron (`cron.py`)

| Method | Path | Profil |
|---|---|---|
| GET | `/api/cron/jobs[?profile=]` | Q (wajib untuk tiket native) / fan-out |
| POST | `/api/cron/jobs`; GET/PUT/DELETE `/api/cron/jobs/{id}`; GET `/runs`; POST `/pause`, `/resume`, `/trigger`, `/cancel` | Q (gateway menolak tanpa `profile`) |
| GET | `/api/cron/delivery-targets` | A |
| GET/POST | `/api/cron/blueprints?profile=`, `/blueprints/instantiate?profile=` | Q |

### Skill (`skills.py`, `actions.py`, `status.py`)

| Method | Path | Profil |
|---|---|---|
| GET/PUT | `/api/skills`, `/content?name=`, `/toggle`, `/lock` | A |
| GET/POST | `/api/skills/hub/official`, `/updates`, `/sources`, `/search`, `/preview`, `/scan`, `/install`, `/uninstall`, `/update` | A |
| GET | `/api/actions/{name}/status?lines=` | A |
| GET/PUT/DELETE | `/api/learning/graph`, `/api/learning/node` | A |

### Messaging, pairing, webhook (`messaging.py`, `messaging_relay.py`, `ops.py`)

| Method | Path | Profil |
|---|---|---|
| GET/PUT/POST | `/api/messaging/platforms`, `/{id}`, `/{id}/test`, `/catalog/{name}/install` | A |
| GET/POST/DELETE | `/api/messaging/relay`, `/{p}/link`, `/link/{code}`, `/{p}/accounts/{uid}` | A |
| POST/GET/DELETE | `/api/messaging/telegram/onboarding/start`, `/{id}`, `/{id}/apply` | A / B |
| GET/POST | `/api/pairing`, `/approve`, `/revoke` | A / B |
| GET/POST/DELETE/PUT | `/api/webhooks`, `/enable`, `/{name}`, `/{name}/enabled` | A |

### Plugin (`web_server_dashboard.py`; kanban: `plugins/kanban/dashboard/plugin_api.py`)

| Method | Path | Profil |
|---|---|---|
| ANY | `/api/plugins/{id}/...` (kanban: `/board`, `/tasks*`, `/boards*`, `/profiles*`, `/projects`, `/orchestration`, `/estimate`, `/dispatch`; `?board=`) | A |
| POST multipart | `/api/plugins/kanban/tasks/{id}/attachments` | A |
| GET | `/api/plugins/{id}/status` | A |

### File, git, media (`files.py`, `git.py`)

| Method | Path | Profil |
|---|---|---|
| GET | `/api/fs/list`, `/read-text`, `/read-data-url`, `/git-root`, `/default-cwd` | A |
| POST | `/api/fs/write-text`, `/api/files/mkdir` | A |
| GET/POST | `/api/git/*` (file-diff, worktrees, branches, status, review/\*, worktree/add\|remove, branch/switch, review/stage\|commit\|push\|create-pr, ...) | A |
| POST | `/api/chat/image-upload` `{data_url, filename}` | A |
| GET | `/api/media/proxy?url=` | A |
| GET (unduhan) | `/api/fs/download?path`, `/api/ops/backup/download?archive=`, `/api/files/stream?path` (Range) | Q |

### Audio (`audio.py`)

| Method | Path | Profil |
|---|---|---|
| POST | `/api/audio/transcribe`, `/speak`, `/tts-lease`, `/stt-lease`, `/voice-live/session` | A |
| GET | `/api/audio/elevenlabs/voices`, `/voice-config`, `/voice-live/status` | A |

### Ops, transfer, update (`ops.py`, `transfer.py`, `actions.py`, `status.py`)

| Method | Path | Profil |
|---|---|---|
| POST | `/api/ops/doctor`, `/security-audit`, `/backup`, `/debug-share`, `/import`, `/transfer/restore` | A |
| GET/POST | `/api/ops/backup/chunk` (unduh bertahap), `/api/ops/transfer/chunk` (unggah bertahap, base64) | A |
| POST | `/api/gateway/restart`, `/api/hermes/update`; GET `/api/hermes/update/check` | A |

### Status (`status.py`, `dashboard_auth/routes.py`)

| Method | Path | Profil |
|---|---|---|
| GET | `/api/status`, `/api/health`, `/api/ssh/ownership` | — |
| GET | `/api/auth/me`, `/api/auth/providers`; POST `/api/auth/ws-ticket` | — (remote/OAuth) |

Khusus renderer di browser (Webapp), bukan Electron: `/api/ui-preferences`,
`/api/gateway-connections*`, `/api/webapp/socket-ticket`, `/api/webapp/window-ticket`,
`/api/files/ticket`, `/api/chat/file-upload` (multipart), `/api/desktop-plugins/*`,
`/api/portal`, `/api/cloud/agents`, `/api/relay/{connectionId}/...`.
