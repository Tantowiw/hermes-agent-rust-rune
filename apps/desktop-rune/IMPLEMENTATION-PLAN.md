# Hermes Desktop (Rune): rencana implementasi

Rewrite klien desktop Hermes ke Rust dengan [Rune](https://github.com/anomalyco/rune), **tanpa Electron**.
Backend Python (`gateway/`, `tui_gateway/`, `hermes_cli/`) tetap dipakai apa adanya. App baru hanya klien
yang berbicara dengan protokol gateway yang sudah ada.

Status: draf **rev. 4**, 2026-11-30. Sudah direview dua kali (Fable 5.2 effort high, lalu Mythos 5.2), dan
temuannya sudah diverifikasi ke kode. Semua angka (ukuran, waktu) adalah perkiraan; perkiraan dikoreksi di
gerbang go/no-go setelah Fase 0 (D13).

Pemakaian acuan rencana ini: **Hermes berjalan di VPS, dan app desktop terhubung dari laptop.** Karena itu
koneksi remote dan Bot Screen diprioritaskan lebih awal.

Arah yang sudah disepakati:

- **Full Rust di sisi klien.** Build standar tidak memakai webview maupun runtime JS.
- **Inti portabel sejak hari pertama.** Kode yang sama nantinya juga dipakai untuk klien web (WASM, pengganti
  Webapp React), iOS, dan Android.
- **Server tidak berubah.** Lihat §0.

---

## 0. Cakupan: klien saja, server tetap

| Bagian | Diganti? |
|---|---|
| Hermes di server atau VPS (agent Python, gateway, adapter messaging, cron, memory, skill, Bot Screen Xvnc) | **Tidak.** Tetap jalan seperti sekarang dan di-update lewat `hermes update` |
| App desktop Electron di laptop | **Ya**, diganti app Rune |
| Bot Mode di app desktop | **Ya, sisi klien saja** (lihat §1.4). Orkestrasi group chat, pengiriman relay, dan Bot Screen tetap di server |

**Koneksi ke server.** App Rune memakai jenis koneksi yang sama dengan app Electron: lokal, remote URL (token
atau OAuth), SSH, dan cloud. Server boleh memakai Hermes resmi NousResearch, tidak harus fork ini, selama
protokolnya kompatibel.

**Kompatibilitas versi.** Saat terhubung, klien membaca `runtime.describe` dan menyembunyikan fitur yang tidak
dilayani server (aturan §2.2.9), jadi server yang lebih lama tidak menyebabkan error diam-diam.

**Perubahan di sisi Python hanya ada dua, keduanya opsional dan terpisah:**
- titik masuk `hermes desktop` untuk binary Rune (D11);
- penyajian bundle WASM di Fase 9.

---

## 1. Fakta yang menentukan rencana

Hasil pemetaan fork `Tantowiw/hermes-agent` pada commit `64a0dbbced`.

### 1.1 Ukuran yang diganti

| Bagian | Ukuran (tanpa test) | Catatan |
|---|---|---|
| Main process Electron (`apps/desktop/electron/`) | ~376 file, ~90 rb baris | `main.ts` saja 17,8 rb baris |
| Renderer React (`apps/desktop/src/`) | ~2.170 file, ~480 rb baris | `app/chat` ±54 rb, `app/session` ±29 rb, `app/settings` ±31 rb, `components/assistant-ui` ±24 rb baris |
| Bot Mode (`src/plugins/hermes-bots/`) | 119 file, 1,7 MB | lisensi MIT (Nous Research) |
| Glue CLI Python (`hermes_cli/main_desktop*.py`) | ~2,4 rb baris | `hermes desktop` membangun dan meluncurkan Electron |

Kesimpulan: ini bukan rewrite "shell", tetapi rewrite seluruh UI. Rencana ini memprioritaskan app harian
yang tipis secepat mungkin, lalu menambah fitur berdasarkan nilai pemakaian. Daftar semua area fitur dicatat
di buku paritas (§4.1).

### 1.2 Kontrak backend: machine-readable, tetapi dua katalog

- Sumber kebenaran: `tui_gateway/contracts/*.py` (Pydantic). Generator: `scripts/gen_gateway_contracts.py`.
- Hasil: `apps/shared/src/gateway-contract.openrpc.json` (OpenRPC 1.3.2). Isinya **dua katalog yang
  tumpang tindih**:
  - `methods` (265 method, katalog lama `tui_gateway/server.py`);
  - `x-canonical-methods` (54 method milik session authority). 25 nama ada di kedua katalog, banyak dengan
    schema berbeda (`session.list`, `session.create`, `config.get/set`, `profiles.list`, `groups.create`, ...).
    29 nama hanya ada di canonical (`runtime.describe`, `session.mutate`, `clarify.respond`, ...).
  - Selain itu ada 16 server→client request, 80 notifikasi, dan 917 schema dengan banyak `anyOf` dan
    `additionalProperties` terbuka.
  - File ini **tidak punya `examples`**.
- Dokumen menegaskan `x-canonical-methods` **bukan** daftar method yang boleh dipanggil klien. Daftar yang
  sebenarnya ("served", "refused", "answered by an older handler") di-generate dari tabel dispatch di
  `website/docs/developer-guide/programmatic-integration.md`.
- **162 method masih dilayani "older handler"** dengan status pemilik `decision: undecided`
  (`tests/hermes_cli/serve_handler_ledger.json`). Banyak yang dibutuhkan rencana ini: `profiles.configure`,
  `profiles.create`, `profiles.set_asset`, `cron.manage`, semua `display.*`, `image.generate`, `pet.*`,
  `mcp.*`, `skills.manage`, `toolsets.list`, `onboarding.state`, `vault.*`. Dokumen menyarankan memperlakukan
  `-32601` dari method seperti ini sebagai "tidak tersedia di sini".
- **Event yang tidak ada di katalog:**
  - `apps/shared/src/gateway-events.ts:32-50` mengetik manual empat event prompt (`approval.request`,
    `approval.settled`, `clarify.request`, `clarify.settled`), `session.replay_gap`, dan beberapa event
    sintetis lokal klien.
  - `session.updated` (diterbitkan antara lain di `gateway/session_deferred_pick.py` dan
    `gateway/session_mutations.py`) serta `session.tools_changed` (`gateway/session_local_mcp.py`) tidak ada di
    katalog maupun di file itu.
  - Inventaris lengkap event yang diterbitkan authority adalah tugas Fase 0.
- Dokumen protokol: `apps/desktop/docs/canonical-gateway-protocol.md`,
  `website/docs/developer-guide/{programmatic-integration,gateway-internals,gateway-ssh-clients,gateway-local-sessions}.md`.
- Klien referensi non-Electron: `apps/shared/src/node/gateway-client.ts` (Node, dipakai TUI) dan
  `hermes_cli/gateway_client.py` (Python).

### 1.3 Transport (ringkas)

**Gateway lokal.**
- Electron menjalankan `hermes gateway ensure --json`, mencetak tiket sendiri lewat control socket, dan
  me-restart owner yang basi jika `code_sha` berbeda (`apps/desktop/electron/local-gateway.ts:80-135`).
- Rencana ini memakai jalur yang lebih sederhana dan terdokumentasi, dengan pembagian tugas berikut:
  - `hermes gateway attach --json [--start|--recover]` dipakai untuk **menemukan atau menyalakan** gateway dan
    membaca endpoint-nya. Tiket yang dikembalikannya **terikat ke satu profile**, jadi tidak dipakai untuk dial
    utama.
  - `hermes gateway tickets --serve --json` (proses jangka panjang lewat stdin/stdout) mencetak semua tiket:
    `native-http` per request, dan tiket `interactive` **ber-scope `host`** untuk WebSocket. Dengan scope
    `host`, satu socket melayani semua profile, dan setiap frame memilih profile-nya. Bot Mode butuh ini.
  - `hermes gateway tickets --probe --json` dipakai untuk mengecek apakah host punya perintah `tickets` dan
    *purpose* apa saja yang didukungnya.
- Ketidakcocokan versi ditangani dengan aturan `code_sha` yang sama.
- Desktop tidak memiliki gateway lokal, jadi tidak perlu membunuhnya saat keluar. Gateway tanpa service yang
  dinyalakan `attach` berhenti sendiri saat tidak ada klien, adapter, atau job yang membutuhkannya. Gateway
  yang terpasang sebagai service tetap berjalan.

**Tiket.**
- Sekali pakai, TTL 30 detik, dengan *purpose*: `interactive`, `native-http`, `native-profile-create`,
  `native-profile-registry`.
- Di Unix ada juga control socket `<home>/gateway.sock`. Vektor test-nya ada di
  `apps/shared/src/node/control-socket.vectors.json` (33 vektor).

**WebSocket `/api/ws`.**
- JSON-RPC 2.0, subprotocol `["hermes-gateway-v1", "hermes-gateway-ticket.<t>"]`, tanpa header Origin.
- Urutan handshake:
  1. Server mengirim event `gateway.ready`.
  2. Klien mengirim `client.capabilities {server_requests:true}`.
  3. Klien memanggil `runtime.describe`.
- Heartbeat `gateway.ping` tiap 15 detik; koneksi dianggap mati setelah 45 detik.

**Replay.** Setiap sesi punya `seq` dan `replay_epoch`. Saat reconnect, panggil `session.events.since`. Jika
hasilnya `snapshot_required` atau ada event `session.replay_gap`, panggil `session.resume`.

**REST.** FastAPI di `hermes_cli/web_routers/*.py` untuk settings dan admin. Untuk lokal, autentikasinya
header `X-Hermes-Gateway-Ticket` dengan tiket `native-http` baru per request.

**Remote.**
- URL + token: header `X-Hermes-Session-Token`, dan WebSocket `?token=`.
- URL + OAuth: **jalur native RFC 8252** (loopback + PKCE, `apps/desktop/electron/native-oauth.ts`). Jalur
  cookie lewat window login tertanam (`oauth-login-window.ts`) butuh webview, jadi tidak dipakai.
- **SSH (jalur utama untuk VPS):** memakai kontrak resmi di
  `website/docs/developer-guide/gateway-ssh-clients.md`. Klien menjalankan `gateway attach` dan
  `gateway tickets --serve` **di host lewat SSH**, meneruskan port loopback gateway (`ssh -L`), lalu berbicara
  seperti klien lokal. Artinya jalur SSH memakai kode yang sama dengan jalur lokal; bedanya hanya perintah
  dijalankan lewat SSH. Catatan dari dokumen: perintah SSH non-interaktif sering tidak punya `hermes` di
  `PATH`, jadi klien harus mencari binary-nya.
  - Host lama yang belum punya perintah `tickets` (terdeteksi lewat `--probe`) memakai jalur lama seperti app
    Electron: `hermes serve --isolated` + token sesi. Jalur ini masuk `wire::legacy` dan prioritasnya rendah.
- **Cloud:** penemuan instance saat ini memakai cookie portal di `BrowserWindow`
  (`apps/desktop/electron/portal-session.ts`), jadi perlu spike sendiri (S8).

### 1.4 Bot Mode: pembagian logika

- **Server (tidak perlu di-port):**
  - Orkestrasi group chat canonical: `gateway/hosted_room_*.py`, `tui_gateway/hosted_room_*.py`.
  - Hop/loop guard: `agent/bot_chain.py`.
  - Pengiriman relay dan retry.
  - Seluruh Bot Screen: `tools/bot_desktop/`, `hermes_cli/web_routers/display.py`.
  - Pet.
- **Klien (harus di-port):**
  - Viewer group chat canonical.
  - Kurir relay antar-koneksi (`relay.ts`).
  - Penempatan peer lintas gateway (`canonical-group-peers.ts`).
  - Penggabungan roster dan resolusi @mention (`data.ts`, `routing.ts`).
  - Middleware composer (`/new` → `/compact`).
  - Avatar.
  - Viewer RFB.
  - Auto-raise Bot Screen.
- **Ketergantungan pada older handler:** `profiles.configure`, `cron.manage`, `display.*`, `image.generate`,
  `profiles.set_asset`, `pet.thumb` (§1.2). App Electron bergantung pada hal yang sama, jadi ini bukan risiko
  baru. Klien Rune tetap harus memeriksa ketersediaan per fitur.
- **Engine group chat "desktop" (legacy, sepenuhnya di klien):** hanya untuk room lama. Room baru selalu
  memakai engine gateway (`canonical-group-capabilities.ts:224-231`). Lihat D5.

### 1.5 Yang tidak dimiliki Rune (per rev `fe4f29d`)

Rune adalah framework UI native yang dirender GPU (wgpu + winit, Taffy, Parley), pre-release, dan
**tidak menerima PR**. Ia tidak punya:

- **Webview.** Dipakai di preview pane, yang menyuntikkan JS dan mengirim input terpercaya.
- **Terminal emulator.** Dipakai di xterm.js.
- **Client VNC.** Dipakai di noVNC, khusus Bot Screen.
- **Editor kode penuh.** Dipakai di CodeMirror.
- **Runtime JS untuk plugin.** Plugin dimuat lewat `src/contrib/runtime-loader.ts:410-417`.
- **Audio yang cukup untuk voice:**
  - `Recorder` hanya merekam mikrofon **ke file** dan **hanya di macOS**. Di Linux, Windows, dan web, `start`
    gagal ("recording isn't supported on this platform"). Rune tidak pernah menyentuh sampel audio.
  - `AudioOutput::open` hanya ada di **Linux**. Di Windows, macOS, dan wasm32 hasilnya `Unsupported`.
  - Jadi STT streaming PCM, barge-in, wake word, dan TTS streaming harus memakai stack audio sendiri (D8).
  - **Peredam gema juga hilang.** Semua perekaman di app Electron meminta `echoCancellation` dan
    `noiseSuppression` dari Chromium (`use-mic-recorder.ts:321`, `voice-barge-in.ts:217`,
    `wake-client-capture.ts:114`, `voice-live.ts:306`). Audio mentah dari `cpal` tidak punya itu. Tanpa peredam
    gema, barge-in terpicu oleh suara TTS bot sendiri.

Yang **ada** dan dipakai rencana ini (sudah diverifikasi):
- UI dasar: `AppHandle`, `Markdown::streaming`, `virtual_rows`, `Cx::safe_area` / `keyboard_inset`.
- Integrasi OS: overlay, tray, single instance, deep link, notifikasi dengan aksi, `rune::credentials`
  (penyimpan rahasia), drag-drop, clipboard.
- Lainnya: aksesibilitas AccessKit, katalog i18n JSON, target web eksperimental, host Android.

### 1.6 Laju perubahan upstream

Dalam 30 hari terakhir upstream mencatat **945 commit di `apps/desktop`, 134 di `hermes-bots`, dan 95 ke file
OpenRPC**. Klien yang ditulis ulang akan terus mengejar target yang bergerak. Kebijakan untuk ini ada di §7
(dibekukan per fase, dengan waktu khusus untuk mengejar ketertinggalan).

---

## 2. Arsitektur target

### 2.1 Tata letak

```
apps/desktop-rune/             # nama direktori tetap; isinya klien Rune untuk semua platform
├── Cargo.toml                 # workspace sendiri; berisi [patch.crates-io] Rune (wajib di root workspace)
├── rust-toolchain.toml        # sama dengan Rune (saat ini 1.99.1, termasuk target wasm32)
├── IMPLEMENTATION-PLAN.md     # dokumen ini
├── PARITY.md                  # buku paritas fitur (di-generate, lihat §4.1)
├── THIRD_PARTY_NOTICES.md     # Rune, blobatar, font, aset
├── vendor/rune-web-build/     # salinan scripts/web-build.sh Rune (tidak ikut lewat dependensi git)
├── xtask/                     # gen-contract | check-drift | check-portable | parity-ledger | record-fixtures | snap
├── crates/                    # ── inti portabel: tanpa async runtime, tanpa IO ──
│   ├── hermes-wire/           # tipe hasil codegen: wire::canonical + wire::legacy + event yang diketik manual
│   ├── hermes-proto/          # sans-IO: kanal JSON-RPC, handshake, heartbeat, replay, server request
│   ├── hermes-platform/       # trait platform (§2.4) + implementasi tiruan untuk test
│   ├── hermes-gateway/        # orkestrasi koneksi sebagai state machine efek: dial, reconnect, registry, tiket
│   ├── hermes-model/          # state app murni: sesi, transcript, turn, composer, koneksi, journal input
│   ├── hermes-bots/           # model Bot Mode: roster, routing, kurir relay, viewer group, lease screen
│   ├── hermes-avatar/         # port blobatar (MIT), wajah geometris, sigil, rasterisasi PNG 160 px
│   ├── hermes-rfb/            # client RFB 3.8 (sans-IO; frame lewat Transport)
│   ├── hermes-term/           # emulator terminal + view (alacritty_terminal atau vt100, dipilih di Fase 0)
│   └── hermes-ui/             # view Rune + rune-kit + tema Hermes
├── platform/                  # ── driver async per platform ──
│   ├── native/                # thread tokio, tokio-tungstenite, reqwest+rustls+CA sistem, proses `hermes`,
│   │                          # file store bersama, rune::credentials, portable-pty, cpal, wry (feature `webview`)
│   └── web/                   # spawn_local, web-sys WebSocket/fetch, tiket /api/webapp/socket-ticket,
│                              # REST store bersama, Web Audio
└── apps/                      # ── binary tipis: hanya wiring ──
    ├── hermes-desktop/        # macOS, Windows, Linux
    ├── hermes-web/            # wasm32 (Fase 9)
    └── hermes-mobile/         # iOS/Android (Fase 10)
```

Kode Rust tidak dijadikan workspace di root repo, karena `apps/bootstrap-installer` (Tauri) sudah punya
workspace sendiri dan patch Rune tidak boleh bocor ke sana. Crate plugin (`hermes-plugin-api`) baru dibuat jika
Fase 8 dijalankan (D2).

### 2.2 Prinsip

1. **Dua dunia, satu jembatan yang hemat.**
   - Driver async native berjalan di **thread biasa yang memiliki runtime tokio**. `rune::task::serve` adalah
     pompa pesan, bukan host runtime.
   - IO mendorong event ke antrian bersama lalu membangunkan UI **sekali**. UI menguras antrian di `poll` Rune.
     Jangan memanggil `AppHandle::update` per token, karena itu memicu commit per delta.
   - UI mengirim perintah ke driver lewat channel. View tidak pernah memanggil jaringan.
2. **Model terpisah dari view.** `hermes-model` dan `hermes-bots` adalah state machine murni
   (`step(state, event) -> effects`, gaya `rune::machine`). Aturan dari `apps/desktop/ENGINEERING.md` ikut
   dibawa:
   - merge, jangan clobber;
   - counter generasi untuk menolak respons basi;
   - identitas sesi (durable / runtime / lineage root) dijaga eksplisit.
3. **Kontrak di-generate, bukan ditulis tangan.**
   - `xtask gen-contract` menghasilkan dua namespace, `wire::canonical` dan `wire::legacy`. Masukannya OpenRPC,
     daftar served/refused/older-handler dari `programmatic-integration.md`, dan inventaris event manual.
   - Klien memilih namespace berdasarkan `runtime.describe`.
   - **Cakupan tipe bertahap.** Tipe penuh hanya di-generate untuk method dan event dalam daftar izin
     (`contract/allowlist.txt`), yang ditambah per fase. Method di luar daftar tetap bisa dipanggil
     dengan `serde_json::Value`. Ini mencegah Fase 0 tersandung 917 schema sekaligus.
   - Semua tipe menoleransi field yang tidak dikenal.
   - `xtask check-drift` di CI gagal jika OpenRPC atau daftar method berubah tanpa regenerasi.
4. **Jangan sentuh `apps/desktop`.** App Electron dan React tetap utuh sebagai referensi perilaku, dan karena
   backend juga menyajikan renderer React sebagai Webapp.
5. **Diverifikasi headless.** Setiap layar punya scene Rune dengan state fixture, dicek dengan `--snap` dan
   `--tree` (termasuk peran aksesibilitas), ditambah skrip input `--script`.
6. **Inti tanpa async, platform di pinggir.**
   - Crate di `crates/` tidak memakai async runtime, tokio, `std::fs`, `std::process`, `std::thread`, atau
     socket.
   - Logika jaringan berupa state machine efek. Driver per platform menjalankan efeknya, sehingga masalah
     `Send` vs `!Send` (future `web_sys` tidak `Send`) tidak pernah masuk ke inti.
7. **Full Rust secara default.** Build standar tidak memakai webview dan runtime JS. `wry` hanya ada di balik
   cargo feature `webview` pada adapter native.
8. **Pakai kontrak disk yang sudah ada.**
   - Daftar gateway tersimpan dan preferensi UI adalah file bersama dengan kontrak lock yang dijaga sinkron
     dengan versi Python-nya: `gateway-connections.json` dan `ui-preferences.json` (lihat
     `apps/desktop/electron/gateway-connections-store.ts`, `ui-preferences.ts`). Python juga menyajikannya lewat
     `/api/gateway-connections` dan `/api/ui-preferences`.
   - Klien Rune membaca dan menulis file yang sama dengan kontrak lock yang sama: direktori `<store>.lock`,
     token owner, tunggu 3 detik, lock basi dibongkar setelah 10 detik, ganti lewat temp+rename. Dengan begitu
     migrasi dari Electron otomatis, dan kedua app bisa hidup berdampingan.
   - Token OAuth ada di file terpisah dengan kontrak yang sama: `gateway-connection-tokens.json`.
   - Rahasia mengikuti `secret-storage-policy.ts`: default *envelope* `{encoding: 'plain'}` dengan mode file
     0600, keychain hanya opt-in, karena keychain macOS bisa memunculkan dialog yang memblokir.
   - **Envelope `safeStorage` tidak bisa dibaca klien Rune.** Itu enkripsi milik Chromium, dipakai jika pengguna
     mengaktifkan keychain di app Electron. Aturannya:
     - klien Rune **tidak pernah menimpa atau menghapus** envelope yang tidak bisa dibacanya, supaya app
       Electron tetap bisa memakainya;
     - koneksi seperti itu ditandai "perlu login ulang" di app Rune;
     - rahasia baru yang ditulis app Rune memakai envelope `plain` (default), atau `rune::credentials` dengan
       tag encoding sendiri jika pengguna memilih keychain.
9. **Toleran terhadap server.** Setiap fitur memeriksa ketersediaan method-nya (lewat `runtime.describe`, atau
   `-32601` saat dipanggil). Fitur yang tidak dilayani disembunyikan dengan penjelasan, bukan error.

### 2.3 Dependensi utama (dikunci di Fase 0)

| Kebutuhan | Crate |
|---|---|
| UI | `rune` (pin rev `dev`), `rune-kit` (`markdown`, `mermaid`, `math`, `syntax`), `rune-notify`, `rune-i18n` |
| Inti | `serde`, `serde_json`, `thiserror`, `tracing` |
| Jaringan native | `tokio`, `tokio-tungstenite`, `reqwest` (rustls) + `rustls-platform-verifier` (CA sistem, pengganti `electron/system-ca.ts`) |
| Jaringan web | `web-sys` (WebSocket, fetch), `wasm-bindgen-futures`. Aturannya `spawn_local` + `AppHandle::update`; fiber JSPI `rune::task` hanya ada di Chromium 137+ |
| Codegen | generator sendiri di `xtask`, dibantu `typify` untuk JSON Schema bila cocok |
| Rahasia | `rune::credentials` (opt-in) + file 0600 (default) |
| Audio (D8) | `cpal` (native: rekam/putar PCM) + `rubato` (resample ke 16 kHz) di native; Web Audio (AudioWorklet) di web; `rune-media` hanya untuk memutar file media. Peredam gema dan bising: lihat D8 |
| Terminal | `alacritty_terminal` jika lolos cek wasm32, kalau tidak `vt100`; `portable-pty` (native) |
| RFB | implementasi sendiri; `flate2` (ZRLE / Tight), `jpeg-decoder` (Tight JPEG) |
| Log | `tracing-subscriber` + `tracing-appender` (rotasi `desktop.log`); panic hook menulis laporan crash lokal |
| Webview (opsional) | `wry` sebagai child window, hanya dengan feature `webview`; kemungkinan tidak jalan di Wayland |
| Paket / update | `cargo-packager` untuk dmg/zip dan AppImage. **Dukungan MSIX belum diverifikasi**, mungkin perlu tool terpisah. Updater dan feed-nya milik fork sendiri (D9); `update-feed.cjs` khusus format electron-updater dan tidak bisa dipakai langsung |

### 2.4 Portabilitas: desktop, web, iOS, Android

**Trait di `hermes-platform`.** Trait ini dijalankan oleh driver per platform. Inti hanya melihat efek dan
event-nya.

| Trait | Native | Web | Mobile |
|---|---|---|---|
| `Transport` (WebSocket teks/biner) | `tokio-tungstenite` | `web_sys::WebSocket` | native |
| `Http` | `reqwest` | `fetch` | native |
| `TicketSource` | `gateway attach` + `tickets --serve`, dijalankan langsung (lokal) atau lewat SSH (VPS); token / OAuth loopback+PKCE (remote URL) | `POST /api/webapp/socket-ticket` (same-origin dengan dashboard) | token / OAuth (remote URL); SSH menyusul |
| `Clock` / timer | tokio time | `setTimeout` (`gloo-timers`) | native |
| `SharedStore` (koneksi, preferensi UI) | file bersama + kontrak lock | `/api/gateway-connections`, `/api/ui-preferences` | file app |
| `KvStore` (journal input, cache) | file di direktori app | IndexedDB | file app |
| `SecretStore` | file 0600 / `rune::credentials` | tidak ada (cookie dashboard) | Keychain / Keystore |
| `AudioIo` (PCM masuk/keluar, level) | `cpal` | Web Audio | API OS |
| `PtySource` | PTY lokal / ssh / WS PTY backend | WS PTY backend | WS PTY backend |

**Matriks fitur per platform.**

| Fitur | Desktop | Web | iOS / Android |
|---|---|---|---|
| Gateway lokal (spawn `hermes`) | ✅ | — (disajikan dashboard) | — |
| Gateway remote / SSH | ✅ | same-origin saja | remote |
| Cloud | setelah spike S8 | — | setelah S8 |
| Chat, sesi, settings, Bot Mode | ✅ | ✅ | ✅ (layout ringkas) |
| Bot Screen (RFB lewat WS) | ✅ | ✅ | ✅ (sentuh) |
| Terminal | ✅ lokal + backend | backend | backend |
| Voice | `cpal` | Web Audio | API OS |
| Tray, global shortcut, deep link, update sendiri | ✅ | — | deep link / push |
| Preview web | browser sistem (+ `wry` opsional) | tab baru | browser sistem |

**Aturan yang dijaga CI (`xtask check-portable`).**
- Semua crate di `crates/` wajib `cargo check` untuk `wasm32-unknown-unknown` sejak Fase 0.
- Crate inti non-UI (`hermes-wire`, `-proto`, `-platform`, `-gateway`, `-model`, `-bots`, `-rfb`) juga dicek
  untuk `aarch64-apple-ios` dan `aarch64-linux-android`. `hermes-ui` baru ikut dicek untuk iOS/Android di Fase 10.
- Dependensi terlarang di inti dicek otomatis: `tokio`, `reqwest`, `portable-pty`, `cpal`, `wry`, `wasmtime`,
  dan semua async runtime.
- UI responsif sejak awal: lebar ≥ 360 pt, `Cx::safe_area()` / `keyboard_inset()`, dan golden di dua ukuran.

**Kematangan Rune per platform.**
- Desktop: matang.
- Web: eksperimental (`WEB.md`).
- Android: host Kotlin + `LayerHost` berjalan (`ANDROID.md`).
- iOS: lewat `LayerHost` / `CAMetalLayer` (milestone M6 Rune).

Yang disiapkan sekarang hanya portabilitas kodenya. Jadwal web dan mobile mengikuti Rune.

---

## 3. Keputusan

| ID | Pertanyaan | Keputusan | Status |
|---|---|---|---|
| **D1** | Preview web | Default: link dibuka di browser sistem; preview file (teks, kode, gambar, markdown, diff) dirender native. `wry` hanya lewat feature `webview`. preview-act/annotate tidak ada di build standar. | ✅ disepakati |
| **D2** | Plugin | Plugin bawaan (`hermes-bots`, `kanban`, `radio`) di-port sebagai modul Rust. Plugin pihak ketiga arahnya **WASM**, tetapi **dikeluarkan dari jadwal sampai ada kebutuhan nyata**. Saat dijalankan, bentuknya ABI pesan sederhana di atas core-wasm, bukan component model penuh, karena browser tidak punya component model. Desainnya juga harus mencakup paket plugin gabungan agent+desktop (`hermes_cli/desktop_plugin_halves.py`), RPC `plugin.<id>.<name>`, dan `plugin.card`. Alternatif yang dicatat: `rune-luau` (siap, ter-sandbox, jalan di web, tetapi C++, jadi bertentangan dengan full Rust). | ✅ arah disepakati, ditunda |
| **D3** | Urutan platform | macOS dulu (Rune paling matang di sana), lalu Linux, lalu Windows. CI build ketiganya sejak Fase 0. | usulan |
| **D4** | Format paket | dmg + zip (Mac), AppImage (Linux), MSIX (Windows, tool menyusul verifikasi). Feed update ditentukan di D9. | usulan |
| **D5** | Engine group chat legacy | Tidak di-port. Room legacy ditampilkan read-only dengan ajakan membuat ulang di engine gateway. | usulan |
| **D6** | Kontribusi ke upstream | Tidak untuk sekarang. Semua kode di `apps/desktop-rune/`. | usulan |
| **D7** | Web dan mobile | Inti portabel sejak Fase 0 (§2.4). Web di Fase 9, mobile di Fase 10. Desktop tetap prioritas. | ✅ disepakati |
| **D8** | Stack audio | `AudioIo`: `cpal` + `rubato` di native, Web Audio di web. `rune-media` hanya untuk memutar file. **Peredam gema dan bising** dipilih lewat spike S7, dengan urutan pilihan: (1) pemrosesan suara bawaan OS (macOS Voice Processing I/O, mode komunikasi WASAPI di Windows, modul echo-cancel PipeWire/PulseAudio di Linux); (2) pustaka WebRTC audio processing (C++, pengecualian dari full Rust, hanya di adapter native); (3) tanpa peredam gema: barge-in dimatikan saat TTS diputar. Di web, Web Audio / `getUserMedia` sudah menyediakannya. | usulan |
| **D9** | Identitas rilis | Nama app, bundle id, identitas tanda tangan (Apple Developer ID, sertifikat Windows), dan hosting feed update **milik fork**. Tidak boleh memakai identitas atau feed Nous Research. Perlu dipilih pemilik fork. | **perlu keputusan** |
| **D10** | Hidup berdampingan dengan Electron | Bundle id berbeda; file store bersama (§2.2.8); deep link `hermes://` tetap milik Electron sampai pengguna memilih Rune sebagai default; menghormati gerbang update `HERMES_HOME/.hermes-update-in-progress` (`electron/update-gate.ts`). | usulan |
| **D11** | `hermes desktop` | Modul baru `hermes_cli/main_desktop_rune.py` dan opsi `hermes desktop --rune` (kemudian bisa jadi default lewat config). `main_desktop.py` tidak diedit. | usulan |
| **D12** | Batas aksesibilitas | Semua elemen interaktif punya peran dan label AccessKit; alur inti (kirim prompt, approval, ganti sesi, roster bot) bisa dilakukan hanya dengan keyboard; dicek dengan VoiceOver di macOS sebelum setiap rilis; IME CJK diuji di composer. | usulan |
| **D13** | Gerbang go/no-go setelah Fase 0 | Lanjut hanya jika: **S1**: ≥200 delta/detik tanpa frame >16 ms di 60 Hz; **S3**: transcript 2.000 pesan di-scroll stabil 60 fps, first paint <1 detik, dan memori **tidak melebihi app Electron** untuk transcript yang sama; **S2**: dial, stream, dan replay berhasil, baik lokal maupun lewat SSH ke VPS; **S9**: composer memenuhi daftar ceknya. Penulis Rune sendiri belum memutuskan apakah Rune akan menggantikan Electron OpenCode (`PLAN.md` Rune, pertanyaan terbuka 4). Jika gagal: tunda, dan pantau Rune per kuartal, atau evaluasi UI Rust lain dengan kriteria yang sama. | usulan |

---

## 4. Fase

Setiap fase punya **kriteria selesai** yang bisa diverifikasi. Perkiraan waktu per fase mengasumsikan satu
developer dibantu agent AI dan **belum termasuk cadangan**. Cadangan 15% untuk mengejar upstream (§7)
ditambahkan di tabel jadwal (§5).

### 4.1 Buku paritas

`xtask parity-ledger` menghasilkan `PARITY.md` dari `apps/desktop/src/app/*`, plugin bawaan, dan keluarga
method gateway. Setiap area mendapat status: fase target, "di luar cakupan", atau "belum dijadwalkan". Daftar ini
dibuat ulang setiap sinkron upstream, sehingga area baru tidak terlewat.

Area yang belum punya fase di rencana ini dan harus dipetakan di ledger:

| Area | Perkiraan penempatan |
|---|---|
| capabilities (±16 rb baris: skill, tool, MCP per profile) | Fase 2b sebagian, sisanya Fase 3 |
| projects | Fase 2b |
| vault (`vault.*`, server request `secret`) | prompt `secret` / `sudo` di 2a, UI vault di 2b |
| cron umum (di luar routines bot) | Fase 3 |
| messaging platform setup, connectors | Fase 2b atau via Webapp |
| billing, free tier, subscription | via Webapp dulu |
| artifacts, session import, handoff, reactions, MoA | Fase 6–8 |
| starmap, learning, insights, webhooks, pairing, tours, command center, agents | belum dijadwalkan |
| pets (galeri, generate, overlay) | thumbnail di Fase 3, sisanya Fase 8 |

### Fase 0: Fondasi, spike, dan gerbang (3–4 minggu)

- **Workspace:** tata letak §2.1, pin Rune, `[patch.crates-io]`, `rust-toolchain.toml`, salinan `web-build.sh`,
  `THIRD_PARTY_NOTICES.md`.
- Kerangka trait `hermes-platform` dan crate kosong, supaya batas inti/platform ada sebelum kode ditulis.
- **CI:** build + clippy + test di macOS, Linux, Windows; `check-portable` sesuai §2.4.
- **Kontrak:**
  - inventaris semua `event_type=` yang diterbitkan authority (`gateway/`, `tui_gateway/`);
  - parser daftar served/refused/older-handler;
  - `xtask gen-contract` → `wire::canonical` + `wire::legacy`, dengan daftar izin awal yang hanya berisi
    method dan event untuk Fase 1 dan 2a;
  - `xtask record-fixtures` merekam frame nyata dari gateway uji (dengan LLM tiruan
    `tests-js/scripts/mock-server.ts`) sebagai fixture round-trip, menggantikan `examples` yang tidak ada.
- **Bekukan commit referensi upstream untuk Fase 0–1** (§7).
- **Spike**, dalam urutan berikut (masing-masing maksimal 2–3 hari, hasilnya dicatat di dokumen ini):
  - **S1 (go/no-go):** thread tokio + antrian event + satu wake + drain di `poll`. Ukur dengan stream sintetis
    200 delta/detik.
  - **S3 (go/no-go):** transcript 2.000 pesan nyata dengan `Markdown::streaming` + `virtual_rows`. Ukur FPS
    scroll, first paint, memori.
  - **S2 (go/no-go):** `gateway attach` → tiket `interactive` scope `host` dari `tickets --serve` →
    `runtime.describe` → `session.list` → kirim prompt → stream → putus → replay. Dijalankan dua kali: terhadap
    gateway lokal, dan **lewat SSH ke VPS** (kontrak `gateway-ssh-clients.md`). Catat juga nilai
    `gateway.ready.session_authority` dan hasil `tickets --probe` dari VPS.
  - **S9 (go/no-go):** composer di Rune (`rune-edit`). Daftar cek: multi-baris dengan tinggi otomatis, tempel
    dan drag gambar, pill @mention, undo/redo, completion slash sebagai popover, IME CJK, dan teks 10.000
    karakter tanpa lag.
  - **S5:** RFB minimal (Raw + DesktopSize) ke `Xvnc` di container `nousresearch/hermes-agent:*-desktop`.
  - **S7:** `cpal` rekam dan putar PCM 16 kHz di macOS, Linux, Windows, **termasuk uji peredam gema** sesuai
    urutan pilihan D8: putar TTS sambil merekam, lalu ukur seberapa banyak suara TTS bocor ke rekaman.
  - **S6:** `hermes-web` menampilkan `session.list` di browser dengan tiket `/api/webapp/socket-ticket`.
  - **S4:** `wry` sebagai child window. Hanya untuk feature opsional; tidak memblokir apa pun.
  - Cek kecil: apakah `alacritty_terminal` bisa di-build untuk wasm32. Kalau tidak, pakai `vt100`.

**Selesai jika:** CI hijau, `check-portable` lolos, fixture terekam, dan **gerbang D13 diputuskan secara
tertulis**.

### Fase 1: Klien gateway (3–5 minggu)

`hermes-proto`, `hermes-gateway`, dan driver `platform/native`, tanpa UI.

- **Protokol:** handshake, heartbeat, korelasi id, server→client request (`approval`, `clarify`, `sudo`,
  `secret`, `display.install.sudo`, ...), replay per sesi, penanganan kode tutup 1013 / 4403.
- **Lokal:** resolusi binary `hermes` (urutan `resolveHermesBackend`, `electron/main.ts:4815`),
  `gateway attach` untuk menemukan atau menyalakan, `tickets --serve` untuk semua tiket (WebSocket scope
  `host`), aturan `code_sha` (restart owner basi).
- **SSH (prioritas, untuk VPS):** perintah yang sama dijalankan lewat satu kanal SSH (`ControlMaster`), port
  loopback diteruskan dengan `ssh -L`, pencarian binary `hermes` di host, `tickets --probe`. Port dari
  `electron/ssh-connection.ts`, tetapi memakai kontrak `gateway-ssh-clients.md`.
- **Remote URL:** token, dan OAuth loopback/PKCE. Spike **S8** untuk cloud.
- **REST:** tiket `native-http` baru per request (dan per retry); CA sistem.
- **Store bersama (§2.2.8):** baca/tulis `gateway-connections.json`, `gateway-connection-tokens.json`, dan
  `ui-preferences.json` dengan kontrak lock yang sama; envelope `safeStorage` dibiarkan utuh. Termasuk test
  bersama terhadap implementasi Python (`hermes_cli/gateway_connections.py`).
- **Ketahanan:**
  - journal input yang tahan crash dan menghormati receipt admission
    (`canonical-gateway-protocol.md`, bagian durable submit);
  - identitas klien (`client.capabilities {client:{name,version}}`, `source:"gui"` di `session.create`);
  - menghormati gerbang update (`.hermes-update-in-progress`).
- **Log** ke `desktop.log` dengan rotasi; panic hook.

**Selesai jika:**
- Lolos 33 vektor control socket dan semua fixture terekam.
- Lolos test integrasi terhadap gateway sungguhan di `HERMES_HOME` sementara: kirim prompt → stream →
  putuskan koneksi → replay tanpa event hilang atau ganda; crash di tengah kirim → pesan tidak hilang dan tidak
  terkirim dua kali.
- Koneksi yang disimpan di app Electron muncul di klien Rune, dan app Electron tetap bisa membaca store setelah
  klien Rune menulisnya (termasuk entri `safeStorage`).
- Test yang sama lolos lewat SSH ke host uji.

### Fase 2a: Chat tipis harian (4–6 minggu)

Cakupannya sengaja sempit:

- Satu window. Koneksi: gateway lokal, **dan koneksi yang sudah tersimpan** di store bersama (SSH dan
  URL + token), termasuk VPS. Pemilih koneksi sederhana; layar tambah/edit koneksi belum dibuat, jadi koneksi
  baru untuk sementara ditambahkan lewat app Electron atau dengan mengedit store.
- Daftar sesi; transcript (markdown streaming, kode, tool pill, reasoning); composer (slash/path completion,
  lampiran, interrupt).
- Approval, clarify, prompt `secret` / `sudo`.
- Ganti judul dan arsip; model picker.
- **Settings dan onboarding tidak dibuat dulu.** Tombol "Buka Settings" membuka Webapp Hermes di browser
  sistem, dan diasumsikan Hermes sudah dikonfigurasi.
- Baseline aksesibilitas (D12).
- **Build macOS bertanda tangan dan ternotarisasi, dengan pengecekan update manual**, di akhir fase (D9).

**Selesai jika:**
- Kamu memakai app ini setiap hari untuk chat **dengan Hermes di VPS** tanpa membuka app Electron.
- Koneksi putus (laptop tidur, jaringan berganti) pulih sendiri tanpa kehilangan pesan.
- Golden ±20 scene lolos di CI.
- Build macOS terpasang dari dmg.

### Fase 2b: Chat lengkap (6–9 minggu)

- Layar kelola koneksi (tambah, edit, hapus, uji) untuk SSH, URL + token, dan OAuth.
- Settings native inti: config + schema, model/provider, profile, skill/toolset/MCP (capabilities), vault.
- Onboarding (`onboarding.*`, `setup.*`, OAuth provider lewat browser sistem).
- Window sesi terpisah.
- Command palette; projects.
- Operasi sesi lengkap lewat `session.mutate` (branch, rewind, kompres, workspace).
- Subagent, todo, usage.
- Kerangka i18n (en dulu); uji IME CJK.

**Selesai jika:** alur chat, settings, dan onboarding tidak lagi membutuhkan Webapp atau Electron.

Prompt per bagian: `FASE2B-PROMPTS.md` (13 prompt, satu per sesi). Log kemajuan Fase 2b dibuat di Prompt 1.

**Urutan diubah (2026-12-01, keputusan pengguna):** Fase 3 dikerjakan setelah Prompt 1, 2, 3, 5, 9 dan 8a (hanya
kompres) dari Fase 2b, sebelum sisanya (Prompt 4, 6, 7, 8b, 10, 11, 12, 13). Alasan: Hermes dipakai terutama lewat
Bot Mode, jadi app baru berguna setelah roster, Bot Chat, dialog bot, avatar dan routines ada. Fase 2b baru resmi
tertutup setelah sisa itu. Prompt Fase 3: `FASE3-PROMPTS.md` (F3-1 sampai F3-6). Dogfooding Fase 2a untuk chat
biasa diturunkan menjadi uji fondasi singkat; dogfooding sungguhan bagi pengguna adalah Bot Mode (F3-6).

**Fokus macOS dulu (2026-12-01, keputusan pengguna):** matriks CI desktop-rune kini macOS + Ubuntu (Windows dicabut
sampai Fase 7). Kode khusus macOS hanya di `platform/native` di balik `cfg(target_os = "macos")`; inti portabel tetap
lolos `check-portable --strict` (wasm32, iOS, Android) agar klien web dan mobile tidak dipersulit. Job macOS GitHub
yang antre tanpa runner lebih dari sekitar 15 menit, atau dibatalkan tanpa langkah, diganti dengan menjalankan
langkahnya di Mac pengguna (`apps/desktop-rune/scripts/ci-macos.sh`) dan dilaporkan sebagai bukti lokal.

### Fase 3: Bot Mode inti (3–4 minggu)

- **Roster:**
  - gabungan `profiles.list` dari semua koneksi (port `buildAgentRoster`,
    `electron/connection-registry.ts:782-866`, termasuk handle `@nama-device`);
  - filter "Active now", pencarian;
  - hide/unhide;
  - section dengan drag-drop.
- **Bot Chat canonical:** dicari lewat `canonical_session`, disematkan, `/new` diarahkan ke `/compact`, dan
  "Open recent session".
- **Dialog bot:** New Agent (cepat dan Advanced, termasuk "Create on"), Edit, Duplicate, Delete. Penulisan
  BotMeta dengan CAS (`profiles.configure`).
- **Avatar:** port blobatar 2.7.0 (MIT), wajah geometris + sigil, pose animasi, upload dan potret AI
  (`image.generate`), thumbnail pet, backfill PNG 160 px.
- **Routines** (`cron.manage`) dan UI cron umum.
- Routing per bot (`ProfileRoute`) dan lease socket per rute.
- Pengecekan ketersediaan per fitur untuk semua method older handler (§2.2.9).

**Selesai jika:** alur `website/docs/user-guide/bot-mode.md` sampai bagian Routines berjalan, termasuk bot di
koneksi kedua (mis. VPS).

### Fase 4: Bot Screen (3–4 minggu)

Dimajukan karena fitur ini memang untuk host Linux tanpa layar seperti VPS, dan tidak bergantung pada group
chat.

- **`hermes-rfb`:**
  - RFB 3.8, security None, ClientInit shared;
  - encoding Raw, CopyRect, ZRLE, Tight;
  - pseudo-encoding DesktopSize, Cursor, LastRect;
  - input pointer/keyboard; `ClientCutText` ≤256 KiB.
- **Panel Screen:**
  - `display.status` / `start` / `observe`; `/api/display/ws?display_ticket=`;
  - kode tutup 4000 / 4001 / 4401 / 4403;
  - take over dan hand back dengan pengecekan `epoch`; view-only jika bukan pemegang lease;
  - thumbnail; alur install dengan kartu sudo.
- Auto-raise Bot Screen (`tool.start` untuk `computer_use*` / `browser_*`, cooldown 30 detik).

**Selesai jika:** take over → login di browser bot → hand back berhasil terhadap container `-desktop`, dan
terhadap Bot Screen di VPS lewat koneksi SSH.

### Fase 5: Bot Mode lanjutan dan terminal (4–6 minggu)

- **Group chat (engine gateway):**
  - daftar room, buat, ganti nama, bubarkan;
  - log dengan paging `groups.log` dan deteksi lubang;
  - `groups.state` dan reset saat `authority_epoch` berubah;
  - event `groups.changed`; polling cadangan;
  - send idempoten dengan journal `event_id` (`KvStore`);
  - stop, continue, retry, approve, discard; lampiran;
  - render semua jenis event log.
- **Peer lintas gateway:** invite → verifikasi `installation_id` / `catalog_digest` → register; perpanjangan
  kursi tiap 20 jam; revoke.
- **Kurir relay:** `bot_relay.roster.sync` tiap 60 detik; drain dipicu `bot_relay.outbox.pending`; lane serial
  per target; aturan settle persis seperti `relay.ts:680-785`.
- Teammate waits.
- **`hermes-term`:** emulator dari Fase 0; sumber PTY lewat trait (WS PTY backend `hermes_cli/pty_session.py`,
  PTY lokal, ssh); terminal read-only untuk output agen; "buka di terminal sistem".

**Selesai jika:**
- Room 3 bot menyelesaikan diskusi 3 ronde terhadap gateway uji.
- Pesan bot→bot lintas dua gateway settle tepat sekali, termasuk setelah app di-restart di tengah pengiriman.
- `vim` dan `htop` berjalan benar di terminal lokal dan di terminal VPS.

### Fase 6: Voice, file, git, preview (8–10 minggu)

- **Voice lewat `AudioIo` (D8):**
  - rekam PCM dengan peredam gema dan bising hasil spike S7;
  - meter level dari timestamp audio (aturan `ENGINEERING.md`);
  - STT streaming PCM lewat WS (`voice-stream.ts`), barge-in, wake word 16 kHz;
  - TTS streaming per bot lewat `/api/audio/speak-stream` pada rute bot;
  - efek suara.
  - Voice WebRTC (`voice-live.ts`) ditunda.
- **File browser:** baca direktori, preview native (teks, kode, gambar, markdown, diff; PDF lewat aplikasi
  sistem), watch, dengan pengerasan baca file setara `electron/hardening.ts` (blok path sensitif).
- **Git:** subset review (status, diff, commit) dari 21 kanal `git:*`.
- **Preview** sesuai D1.

### Fase 7: Platform dan rilis (4–6 minggu)

- **Integrasi OS:** single instance, deep link `hermes://` (D10), tray dan minimize-to-tray, notifikasi dengan
  aksi, Quick Entry dengan global shortcut, keep-awake, izin mikrofon.
- **i18n:** konversi 9 locale (en, zh, zh-hant, ja, ar RTL, ru, fr, de, es) dari modul TS ke katalog JSON
  `rune-i18n` lewat skrip yang bisa diulang.
- **Tema:** skin, aksen, sinkron backend.
- **Paket dan update:**
  - Linux (AppImage) dan Windows (MSIX atau alternatifnya);
  - auto-update di ketiga OS dengan feed fork (D9);
  - payload Python bundled memakai ulang `scripts/bundles/stage.py`.
- **Instalasi pertama tanpa Python:** `apps/bootstrap-installer` memakai Tauri (webview). Gantikan dengan
  installer Rune, atau andalkan skrip install `hermes` + payload bundled.
- `hermes desktop --rune` (D11).
- Laporan crash lokal dan opsi berbagi diagnostik, dengan izin pengguna (sama dengan `shared_metrics`).

**Selesai jika:** build rilis terpasang dan bisa update sendiri di ketiga OS, dan `hermes desktop --rune`
membuka app Rune.

### Fase 8: Sisanya (terbuka)

- Port plugin bawaan `kanban` dan `radio`.
- Platform plugin WASM, hanya jika ada kebutuhan (D2).
- Overlay: HUD, pet overlay, wake indicator.
- Area "belum dijadwalkan" di buku paritas.
- Editor kode lebih lengkap, review git penuh, voice WebRTC, impor tema VS Code, find-in-page.

### Fase 9: Klien web WASM (6–10 minggu)

- `apps/hermes-web` di atas inti yang sama, ditambah `platform/web`.
- Autentikasi same-origin: tiket `/api/webapp/socket-ticket` dan cookie sesi dashboard, mengikuti
  `web/src/lib/gatewayClient.ts`.
- Voice lewat Web Audio; terminal lewat WS PTY backend; tanpa gateway lokal, tray, atau update sendiri.
- Diuji di Chrome, Firefox, Safari (WebGPU, dengan fallback WebGL2); ukuran wasm dipantau.
- Usulan cara backend menyajikan bundle WASM berdampingan dengan Webapp React, sebagai perubahan Python kecil dan
  terpisah.

**Selesai jika:** alur Fase 2–5 berjalan di browser terhadap dashboard Hermes, tanpa React.

### Fase 10: Mobile (terbuka, bergantung pada milestone M6/M7 Rune)

- `apps/hermes-mobile`: Android (host Kotlin `dev.rune.RuneActivity`) dan iOS (`LayerHost` dalam shell Swift).
- Koneksi remote saja; push notification; layout ringkas yang sudah diuji sejak Fase 2.
- Bot Screen dengan input sentuh; terminal lewat WS PTY backend.

---

## 5. Jadwal kumulatif

Kolom "jumlah fase" adalah penjumlahan langsung durasi fase di §4. Kolom "dengan cadangan" menambahkan 15%
untuk mengejar upstream (§7), dengan 1 bulan = 4,33 minggu.

| Titik | Sampai fase | Jumlah fase | Dengan cadangan 15% | Arti |
|---|---|---|---|---|
| Gerbang go/no-go | 0 | 3–4 minggu | 3,5–4,5 minggu | Rune terbukti sanggup, atau rencana dihentikan dengan murah |
| Klien gateway | 1 | 6–9 minggu | 1,6–2,4 bulan | Koneksi lokal dan SSH, replay, store bersama teruji |
| **Chat tipis harian ke VPS** | 2a | 10–15 minggu | **2,7–4 bulan** | Chat sehari-hari tanpa Electron, build macOS bertanda tangan |
| Chat lengkap | 2b | 16–24 minggu | 4,2–6,4 bulan | Settings, onboarding, kelola koneksi, tanpa Webapp |
| **Bot Mode inti** | 3 | 19–28 minggu | **5–7,4 bulan** | Roster, Bot Chat, avatar, routines |
| **Bot Screen** | 4 | 22–32 minggu | **5,8–8,5 bulan** | Melihat dan mengambil alih desktop bot di VPS |
| Bot Mode lanjutan + terminal | 5 | 26–38 minggu | 6,9–10,1 bulan | Group chat, relay, terminal |
| **Setara untuk pemakaian sehari-hari** | 7 | 38–54 minggu | **10–14,5 bulan** | Voice, file, git, rilis + update di 3 OS |
| Klien web | 9 | +6–10 minggu | +1,6–2,7 bulan | Webapp tanpa React, kode sama dengan desktop |
| Mobile, plugin, sisanya | 8, 10 | terbuka | terbuka | |

Rentang akhirnya (10–14,5 bulan) hampir sama dengan rev. 3 (11–14 bulan), tetapi sekarang tabelnya benar-benar
hasil penjumlahan fase. Di rev. 3, tabel dan jumlah fase berbeda sekitar 25%. Perubahan durasi fase di rev. 4:
Fase 0 bertambah satu minggu (spike S9 dan uji peredam gema), Fase 1 bertambah satu minggu di batas atas (SSH),
dan Fase 2b naik dari 4–6 menjadi 6–9 minggu.

Cara memangkas jadwal adalah memotong cakupan lewat buku paritas, bukan mempercepat fase.

---

## 6. Strategi pengujian

- **Unit:** state machine `hermes-model`, `hermes-gateway`, `hermes-bots`. Kasus diterjemahkan dari test TS yang
  ada (`src/api/canonical-*.test.ts`, `group-*.test.ts`) sebagai test perilaku.
- **Kontrak:**
  - round-trip fixture terekam;
  - 33 vektor control socket;
  - test bersama kontrak lock store terhadap implementasi Python;
  - `check-drift` di CI.
- **Integrasi:**
  - gateway Python sungguhan di `HERMES_HOME` sementara dengan LLM tiruan;
  - dua gateway lokal untuk relay dan multi-koneksi;
  - container `-desktop` untuk Bot Screen.
- **UI:**
  - golden PNG dikunci ke **satu runner** (macOS), karena rasterisasi teks berbeda per OS;
  - scene diberi **state fixture**, bukan gateway hidup;
  - dump `--tree` diperiksa juga untuk peran dan label aksesibilitas;
  - skrip `--script` untuk alur kritis.
- **Performa:** anggaran S1 dan S3 dijadikan test regresi di CI.
- **Perbandingan:** setiap layar baru disertai screenshot Electron dan Rune berdampingan di PR.

---

## 7. Risiko dan kebijakan

| Risiko | Dampak | Mitigasi |
|---|---|---|
| **Churn upstream tinggi** (§1.6) | Klien terus tertinggal | **Bekukan commit referensi per fase**; sinkron di batas fase; laporan drift mingguan dari `check-drift` + buku paritas; ±15% waktu mengejar sudah dihitung di §5 |
| **Bergantung pada method older handler** (status *undecided*) | Fitur bisa hilang di versi server lain | Aturan §2.2.9: cek per fitur, `-32601` membuat fitur disembunyikan; risikonya sama dengan app Electron |
| **Rune pre-release dan tidak menerima PR**; penulisnya belum memutuskan menggantikan Electron mereka sendiri | Kerja ulang saat bump; Rune bisa berbelok | Pin rev; bump terjadwal di PR sendiri; laporkan bug lewat issue; workaround di `hermes-ui`; **gerbang D13** |
| Audio Rune tidak cukup, dan `cpal` tanpa peredam gema | Voice tertunda; barge-in terpicu suara bot sendiri | D8 (`cpal` / Web Audio + urutan pilihan peredam gema); spike S7 di Fase 0 |
| Composer Rune kurang matang (IME, pill, tempel gambar) | Kontrol paling sering dipakai terasa buruk | Spike S9 masuk gerbang D13 |
| Host VPS memakai versi Hermes lama (tanpa `tickets`, tanpa session authority) | Jalur SSH resmi tidak tersedia | `tickets --probe` di S2; jalur lama `serve --isolated` lewat `wire::legacy`; sarankan `hermes update` di host |
| OAuth remote dan cloud | Koneksi tertentu tidak bisa dipakai | OAuth loopback + PKCE; spike S8 untuk cloud |
| Preview web tidak di dalam app (D1) | preview-act/annotate hilang | Diterima; feature `webview` opsional |
| Ekosistem plugin JS hilang | Plugin pengguna tidak jalan | D2; dokumentasikan |
| Webapp tetap React sampai Fase 9 | Dua UI dipelihara sementara | `apps/desktop` tidak disentuh; inti portabel membuat Fase 9 menjadi pekerjaan adapter |
| Target web/iOS Rune eksperimental | Fase 9–10 tertunda | Hanya portabilitas kode yang disiapkan |
| Disiplin portabilitas bocor | Port web/mobile mahal | `check-portable` di CI sejak Fase 0 |
| Merusak state pengguna Electron | Koneksi, token, atau preferensi hilang | Kontrak lock yang sama + test bersama (§2.2.8); envelope `safeStorage` tidak pernah ditimpa; D10 |
| Lisensi dan merek | Masalah distribusi | `THIRD_PARTY_NOTICES.md` (Rune, blobatar, font, aset pet); identitas rilis sendiri (D9) |

---

## 8. Di luar cakupan sampai Fase 8

HUD overlay dan adapter Hyprland/COSMIC, pet overlay, wake indicator, varian Microsoft Store, voice WebRTC,
impor tema VS Code, engine group chat legacy, review git penuh, find-in-page, window OAuth dan challenge di dalam
app (diganti browser sistem), plugin JS format lama (tidak akan didukung), dan semua area berstatus
"belum dijadwalkan" di `PARITY.md`.

---

## 9. Langkah pertama (Fase 0, urut)

1. Buat `apps/desktop-rune/` dengan tata letak §2.1, `Cargo.toml` workspace, pin Rune ke satu rev `dev`, salin
   `[patch.crates-io]`, `rust-toolchain.toml`, dan `THIRD_PARTY_NOTICES.md`.
2. Definisikan trait `hermes-platform` beserta implementasi tiruan, dan tulis `xtask check-portable`.
3. Siapkan CI tiga OS + `check-portable`.
4. **Spike S1, S3, dan S9** (penentu go/no-go). Ketiganya bisa jalan dengan data sintetis, tanpa codegen.
5. Inventaris event, `xtask gen-contract` dengan daftar izin awal, dan `xtask record-fixtures`.
6. **Spike S2** (go/no-go) terhadap gateway lokal dan lewat SSH ke VPS, lalu tulis keputusan gerbang D13.
7. Jika lanjut: spike S5, S7 (termasuk peredam gema), S6, S4, cek wasm32 emulator terminal, lalu
   `xtask parity-ledger`.
8. Pemilik fork menentukan D9 (identitas rilis) sebelum Fase 2a selesai.

### Log kemajuan Fase 0

| Tanggal | Langkah | Status | Catatan |
|---|---|---|---|
| 2026-11-30 | 1. Workspace, pin Rune, patch, toolchain, notices | ✅ | Rune rev `fe4f29d`, Rust 1.99.1. Fitur default Rune mati di workspace dan dinyalakan hanya di `hermes-desktop`, supaya `hermes-ui` bisa dicek untuk wasm32. Build pertama di macOS arm64: 3,5 menit |
| 2026-11-30 | 2. `hermes-platform` + `xtask check-portable` | ✅ | Efek dan input untuk WebSocket, timer, tiket. Pemeriksaan dependensi dilakukan per target (`--filter-platform`); tanpa itu `tokio` dari dependensi bersyarat `wasm-bindgen-futures` muncul sebagai positif palsu. wasm32, iOS, Android lolos |
| 2026-11-30 | (tambahan) `hermes-proto` | ✅ | Kanal JSON-RPC sans-IO: korelasi, deadline 120 detik, handshake `client.capabilities`, heartbeat 15/45 detik dengan grace probe. 11 test meniru `apps/shared/src/json-rpc-channel.ts` |
| 2026-11-30 | (tambahan) Shell UI | ✅ | Sidebar + panel utama, tema terang/gelap; `--snap` dan `--tree` berjalan; 2 test interaksi headless |
| 2026-11-30 | 3. CI tiga OS + `check-portable` | ⏳ | Run pertama: macOS, Windows, dan portable hijau; Linux gagal link karena `libxkbcommon-dev` belum dipasang (sudah ditambahkan) |
| 2026-11-30 | Review kode Fase 0 (Fable 5.2 high) | ✅ | Perbaikan: siklus hidup `Channel` eksplisit dengan satu `Disconnected {code, was_open, by_heartbeat}` termasuk koneksi gagal; request ditolak saat tidak open; ID timer per koneksi (`TimerId::scoped`) dan fire basi diabaikan; timeout per request + `cancel`; `Failed {TimedOut, Disconnected}`; handshake internal + `ServerCaps`; heartbeat restart di setiap `gateway.ready`; replay `open_requests`; jawaban server request first-wins + `decline` 4404; frame biner; tiket disamarkan (`Sensitive`); syarat jam yang tetap jalan saat sleep. `check-portable` per crate dan per triple (desktop, wasm32, iOS, Android), larangan async runtime, `--strict`; larangan IO/jam lewat `crates/clippy.toml`. Lockfile `wgpu` disamakan dengan Rune (30.0.1); `debug = "line-tables-only"` |
| 2026-11-30 | 4a. Spike S1 (stream token) | ✅ PASS | Release, macOS arm64, Runtime tanpa window, produsen tokio di thread sendiri, satu wake per batch. 200/s: 199/s terkirim, CPU frame p99 4,9 ms / maks 5,4 ms, 0 dari 1.200 frame > 16 ms, 1.200 wake untuk 3.989 delta, latensi delta→frame p99 24 ms. 1.000/s: p99 7,6 ms / maks 9,2 ms, 0 dari 600 frame > 16 ms |
| 2026-11-30 | 4b. Spike S3 (transcript 2.000 pesan) | ✅ PASS | `virtual_rows` dalam scroll `stick_bottom`. First paint 13 ms; scroll 60 pt/frame 10 detik (melewati ±900 pesan): p99 0,38 ms / maks 0,74 ms; scroll 300 pt/frame sampai pesan pertama: p99 0,65 ms; lompat ke pesan pertama 1 ms; RSS 18 MiB setelah load, 30–35 MiB setelah scroll. Perbandingan memori dengan Electron pada transcript yang sama belum diukur |
| 2026-11-30 | 4c. Spike S9 (composer) | ✅ PASS | `text_input` headless, 10/10 cek: tinggi tumbuh 44→105 pt dan berhenti di 200 pt; Shift+Enter baris baru, Enter kirim + kosongkan; undo/redo; pill @mention dihapus utuh; popover slash di posisi caret (`Cx::caret`); gambar paste + file drop jadi lampiran; IME Jepang (preedit tidak masuk teks, commit masuk); draf 10.000 karakter: keystroke p99 0,30 ms. Belum diverifikasi headless: scroll di dalam composer setelah batas tinggi, dan posisi jendela kandidat IME asli di macOS/Windows/Linux |
| 2026-11-30 | 5a. Inventaris event | ✅ | `tools/event_inventory.py` (AST) → `contract/event-inventory.json`. Di luar katalog OpenRPC dan `gateway-events.ts`: `agent.step`, `session.updated`, `session.tools_changed` (dicatat di `hermes_wire::manual`); pola `plugin.<id>.<nama>`. `tool.started`/`tool.completed` hanya untuk observer API, bukan stream viewer |
| 2026-11-30 | 5b. `gen-contract` + `hermes-wire` | ✅ | Codegen dari OpenRPC dengan allowlist (`contract/allowlist.txt`, ±60 entri Fase 1/2a); modul `canonical`, `legacy`, `events`, `server_requests`, `types`. Review Fable 5.2 high: model terbuka menyimpan kunci tambahan (`#[serde(flatten)] extra`, mis. `revision` di `session.info`); enum `Unrecognized(String)` yang mengirim balik nilai apa adanya; `EventFrame` menyimpan payload mentah (payload absen = `{}`); deskriptor memakai path `super::types::` (seluruh katalog 415 entri ter-compile); union untagged diurutkan dari yang paling spesifik; CI memicu `check-drift` saat file OpenRPC berubah; `.rs` dipaksa LF. Test memakai frame rekaman asli `apps/desktop/src/lib/execution-authority.frames.json` |
| 2026-11-30 | 5c. `record-fixtures` | ✅ | `cargo xtask record-fixtures` (= `spikes/gate` `f1-record`): gateway terpasang (Hermes v0.23.4, commit `8fc0374`) diisolasi seperti S2, LLM tiruan mode skrip (penanda di prompt: penalaran, `todo_list`, `terminal` dengan output bertahap, perintah berbahaya dengan approvals `manual`, `clarify`, galat provider HTTP 400, jawaban panjang untuk steer/antre/batal/interupsi). 285 frame mentah dua arah → `crates/hermes-wire/tests/fixtures/recorded.json` (satu frame per baris, path sementara → `$ROOT`, dicek tanpa path/nama pengguna). `tests/recorded.rs`: ke-25 method allowlist dijawab sukses dan params/result-nya lolos parse tanpa kehilangan key; koleksi (`session.list`, `profiles.list`, `events.since`, `transcript`, `resume.messages`, `complete.path`) berisi baris; result union tidak jatuh ke `Other`; setiap envelope event lossless; 14 event allowlist bertipe lolos. Dipatok: 7 event allowlist yang tidak dikirim ke viewer GUI di alur ini (`message.interim`, `reasoning.available`, `tool.progress`, `session.title`, `error`, `notice`, `request.cancel`) dan 4 server-request (approval/clarify datang sebagai event `approval.request`/`clarify.request`; sudo/secret butuh kata sandi/rahasia) |
| 2026-11-30 | 6a. Spike S2 lokal | ✅ PASS | `platform/native` (`hermes-native`): driver tokio (WebSocket tanpa Origin, batas waktu connect 15 s yang bisa dibatalkan, Nagle mati), `attach` (timeout, cek loopback/`runtime_protocol`/`code_sha`, tiket `Sensitive`), `TicketServer` (`--probe`, timeout per tiket, kanal ditandai rusak saat desinkron). `hermes-proto` kini memeriksa subprotocol `hermes-gateway-v1`. Terhadap Hermes v0.23.4 terpasang, terisolasi penuh: `HERMES_HOME` dan `HOME` sementara, environment dikosongkan (tanpa rahasia di job launchd), `HERMES_GATEWAY_LOCK_DIR` terpisah, cache `uv` milik spike di `target/`, tanpa bytecode di instalasi pengguna, LLM tiruan; cleanup (stop --yes, kill PID, sapuan launchd) di semua jalur termasuk Ctrl-C; diverifikasi tidak ada perubahan di `~/.hermes`. Hasil: `attach --start` 34 s (profil baru, termasuk pemasangan dependensi Python); `gateway.ready` 11 ms; semua hasil cocok dengan tipe hasil generate; putaran 1: delta pertama 1,1 s, 120 delta bertipe; putaran 2 diputus setelah 5 delta, offline 1,5 s, reconnect + `events.since` (45 delta di-replay) + `session.resume` (74 live); seq 1..=261 tepat sekali tanpa celah |
| 2026-11-30 | 6b. Spike S2 lewat SSH ke VPS | ✅ PASS | `f1-gateway --ssh ubuntu@43.134.18.213` (Ubuntu 24.04, Hermes di `~/.local/bin/hermes`, ditemukan otomatis), dengan izin pemilik fork, terisolasi penuh di `~/hermes-rune-test-<pid>` (HERMES_HOME, HOME, lock dir, cache uv sendiri, env dikosongkan, LLM tiruan di loopback VPS). Probe `tickets --probe` lolos (jalur kontrak resmi, bukan `serve --isolated`). Start pertama home baru 140,8 s (pemasangan dependensi); `start → Ready` 4,4 s lewat ControlMaster + forward loopback; putaran 200 delta; socket diputus di tengah putaran, reconnect otomatis 2,2 s; seq 1..=421 tepat sekali, 71 delta di-replay, 120 live setelah resume, tanpa celah. Sesudahnya: unit `systemd --user` Hermes (termasuk state dan MainPID gateway `aisyah`, dashboard, cron), checksum `~/.hermes/config.yaml` dan `.env`, serta daftar profil sama persis dengan sebelum; tidak ada proses, unit, atau direktori run yang tersisa di VPS; tidak ada master SSH atau control socket tersisa di Mac. Nilai `gateway.ready.session_authority` belum dicatat |
| 2026-11-30 | **Gerbang D13** | ✅ **GO** | S1, S3, S9, dan S2 lokal lolos dengan margin besar. S2 via SSH tidak memblokir: memakai perintah yang sama lewat SSH. Catatan untuk Fase 1: start pertama profil baru (±34 s, sebagian besar pemasangan dependensi) dan start dingin gateway harus punya UI tunggu yang jelas; driver native perlu jam yang tetap berjalan saat sleep |
| 2026-11-30 | Keputusan tertunda: field wajib | ✅ diputuskan | **Tipe tetap ketat, koleksi dibaca per baris.** Bukti fixture: 0 pelanggaran field wajib di 285 frame. Tapi penegakan di tempat lain tidak ada (Python hanya mencatat di `registry.py`, Electron tidak memvalidasi), jadi satu baris rusak tidak boleh mengosongkan daftar: `hermes_wire::rows::<T>(result, "/sessions")` mem-parse tiap baris sendiri dan menyisihkan yang gagal (indeks + baris + alasan untuk log); hasil call tetap tersedia mentah (`GatewayEvent::Response`). Codegen: payload event kini **terbuka** (`extra` flatten) karena fixture menunjukkan authority mengirim key di luar skema (`tool_call_id`/`tool_name` di `tool.start`/`tool.complete`, `admission_id`/`content`/`outcome` di `message.complete`) yang dibutuhkan UI; result method tetap model tertutup (fixture: tidak ada key di luar skema) |
| | 7. Spike S5, S7, S6, S4, cek emulator terminal, `parity-ledger` | belum | |

Crate lain di tata letak §2.1 (`hermes-wire`, `hermes-gateway`, `hermes-model`, dan seterusnya) dibuat saat
langkah yang membutuhkannya dimulai, supaya tidak ada crate kosong.

### Log kemajuan Fase 1

| Tanggal | Langkah | Status | Catatan |
|---|---|---|---|
| 2026-11-30 | `hermes-gateway` (manajer koneksi sans-IO) | ✅ | Siklus `Discover` → tiket `interactive` scope host → socket → `gateway.ready` (deadline 15 s) → `Ready`; backoff 0,5→30 s yang hanya direset setelah koneksi stabil ≥ 5 s; `--start` dibatasi 3 kali per menit; gagal permanen (CLI tidak ada/terlalu lama, tujuan tiket tidak didukung) berhenti dan menunggu `start`. Sesi yang di-*watch* (dengan profil): replay `session.events.since` per sesi, frame live diparkir selama replay, dedupe per seq/epoch, lalu `session.resume` (`omit_messages` bila sudah tersusul). Replay timeout/error tetap melepas frame dan resume; epoch baru, `snapshot_required`, `truncated`, `session.replay_gap` dari server, atau resume yang melompat → `ReplayGap`; `not_found` → `SessionGone`; resume gagal → `ResumeFailed` dan dicoba lagi di reconnect berikutnya. 31 test unit |
| 2026-11-30 | Driver native: discovery | ✅ | `Effect::Discover` menjalankan `attach`, lalu memakai ulang kanal `tickets --serve` bila masih melayani instance yang sama (selain itu membuka yang baru); hanya discovery terbaru yang boleh memasang kanal. Error `attach` bertipe (`AttachError::is_permanent`) |
| 2026-11-30 | Review Fable 5.2 high + F1 | ✅ PASS | Temuan M1–M5 (resume setelah replay timeout, jawaban resume, profil, badai reset backoff, deadline ready) dan minor diperbaiki. Smoke test `f1-gateway` terhadap gateway sungguhan terisolasi: start 34 s; putaran 200 delta; socket diputus di tengah putaran, reconnect otomatis 1,3 s; seq 1..=421 tepat sekali; 39 delta di-replay, 154 live setelah resume; tanpa celah; tidak ada perubahan di `~/.hermes`, job launchd, proses, atau direktori sementara tersisa |
| 2026-11-30 | Store bersama (§2.2.8) | ✅ | Crate portabel `hermes-store` (tanpa IO, lolos wasm32/iOS/Android): normalizer registry, validasi simpan, tampilan publik tanpa rahasia, token OAuth yang terikat ke URL penerbitnya, preferensi UI dengan semantik seed/generation. Lolos fixture bersama `normalize_cases.json` (6 registry, 22 simpan), jadi implementasi ketiga di samping TS dan Python. `hermes-native::store`: lock direktori `<store>.lock` (tunggu 3 s, stale 10 s, token owner, cek kepemilikan sebelum replace, dilepas lewat guard `Drop`), temp 0600 + fsync + rename (retry di Windows), file korup disisihkan, hanya ENOENT berarti tidak ada. Envelope `safeStorage`, `importedFrom`, `importNotices`, dan kunci yang tidak dikenal tetap utuh. Store yang ditulis Hermes lebih baru dibaca tetapi tidak ditulis ulang. Review Fable 5.2 high (diferensial terhadap `connection-registry.ts` asli di Node: 310 registry, 73 simpan, 87 URL; stres Python + Rust bersamaan tanpa kehilangan data) menemukan 2 MAJOR yang sudah diperbaiki: label yang dipotong Electron di tengah emoji (surrogate tunggal) dulu membuat seluruh store dianggap korup lalu diganti, dan host SSH non-ASCII membuat pembacaan panic. Juga diperbaiki: root dengan `..`, API `sign_in` yang mewajibkan URL penerbit, sign-out yang juga menghapus `undecrypted[url]`, pembersihan token yang mengejar ketinggalan di tulis berikutnya, dan rahasia di `DialSnapshot` (termasuk `entry`) yang kini tersamarkan. Uji silang lokal: Python membaca tulisan Rust dan sebaliknya (registry, token, preferensi) |
| 2026-11-30 | Lokal: binary `hermes`, `HERMES_HOME`, gerbang update, `code_sha`, jam saat sleep | ✅ | **`HERMES_HOME`** (`hermes_store::home`, murni, gaya path posix/windows sebagai parameter sehingga aturan Windows teruji di macOS): urutan `resolveDesktopHermesHome` (`HERMES_HOME` → `HERMES_DESKTOP_USER_DATA_DIR` → registry `HKCU\Environment` bila `HERMES_HOME` tidak diset → default platform + `HERMES_DATA_DIR_SUFFIX` → `~\.hermes` lama di Windows), profil menunjuk root-nya; `~`/`$VAR`/`%VAR%` diekspansi seperti CLI Python, dan nilai kosong/spasi berarti tidak diset (Electron membuatnya `cwd/  `). Diferensial terhadap `data-paths.mjs` asli cocok. **Binary** (`hermes_native::resolve_hermes`): tangga `resolveHermesBackend` minus payload bundel dan checkout dev — `HERMES_DESKTOP_HERMES_ROOT` (python venv sendiri / `HERMES_DESKTOP_PYTHON`, `PYTHONPATH`), `HERMES_DESKTOP_HERMES` (PATH, `PATHEXT` sebelum nama polos, shim venv Windows dengan probe import, abaikan exe app desktop dan binary Windows di WSL; dipercaya tanpa probe), instalasi `<home>/hermes-agent` (launcher staged → launcher user-bin historis yang `--version`-nya menyebut instalasi itu → shim `venv` lama kecuali dikelola PM), lalu launcher user-bin yang dipublikasikan (`Install directory:`); `HERMES_DESKTOP_IGNORE_EXISTING=1`; satu retry saat probe timeout; path kanonis tanpa awalan `\\?\`. `hermes` polos di PATH sengaja bukan anak tangga. Probe berjalan dengan environment template (isolasi tetap terjaga); `LocalFacts` hanya menyimpan variabel yang dibaca. Driver me-resolve saat discover dan mengingat hasilnya sampai CLI gagal dijalankan. **Gerbang update**: parser/judge portabel (`hermes_gateway::update_marker`) lolos korpus bersama 51 kasus (fuzz 40k terhadap judge TS oleh reviewer: 0 beda); fakta proses lewat `sysinfo` + `kill(pid,0)` (EPERM = hidup) + cadangan `ps -o lstart=` (UTC) / CIM untuk proses user lain, diingat per masa tunggu. Selama update orang lain hidup (atau marker kosong < 5 s, atau tak terbaca) CLI sama sekali tidak dijalankan: `DiscoverFailure::UpdateInProgress` → `Status::WaitingForUpdate { reason }`, poll 1 s tanpa backoff, tanpa memakai jatah start, status tidak berkedip. Pagar CLI `draining/update_paused` dipetakan ke status yang sama dan diyakini 5 s. Gagal resolve saat file marker ada → bisa dicoba lagi (checkout mungkin sedang ditulis ulang). **`code_sha`**: owner `ready` yang kodenya beda (tanpa peka huruf) di-restart sekali per (profil owner, sha gateway, sha klien) dengan `hermes --profile P gateway restart --detach` (fallback tanpa `--detach` bila exit 2), re-attach tiap 1 s sampai owner diganti atau `restart_wait`; discover bersamaan berbagi satu restart; gerbang dicek lagi sebelum restart. **Jam**: `hermes_native::Clock` — Darwin `CLOCK_MONOTONIC` (terus jalan saat sleep, `clock_gettime(3)`), `CLOCK_BOOTTIME` di Linux/Android lewat `rustix` (tanpa unsafe), `Instant`/QPC di Windows; timer driver diiris ≤ 1 s sehingga timer yang jatuh tempo selama sleep menyala ≤ 1 s setelah bangun. Spike memakai resolver bila `--hermes` tidak diberikan (home terisolasi dipanaskan sekali karena `--version` menolak di home yang benar-benar baru). Review Fable 5.2 high: 0 MAJOR; MINOR yang diperbaiki: gerbang untuk updater milik user lain, gagal resolve saat checkout ditulis ulang, CLI yang ditanya tiap detik saat dipagari, status berkedip, environment penuh di `Debug`, retry probe, `CREATE_NO_WINDOW`, awalan `\\?\`, home `None`, resolusi tiap discover, tes tambahan. F1 terisolasi (kedua mode) lulus: seq 1..=421 tepat sekali; reconnect 0,9 s; tidak ada perubahan dari spike di `~/.hermes`, job launchd, proses, atau direktori sementara |
| | Sisa dari bagian Lokal | belum | Helper `reclaim` checkout milik Electron untuk marker mati yang lock checkout-nya masih dipegang (sementara ditangani pagar CLI); jalan pintas `failedAfterV1Start`; tes integrasi khusus Windows di host Windows (kini unit test dengan aturan Windows palsu); `Clock` belum bisa diinjeksi ke `Driver` untuk menguji sleep |
| 2026-11-30 | REST dengan tiket `native-http` | ✅ | **Peta**: `contract/rest-endpoints.md` (±230 endpoint per area, siapa yang memilih profil, aturan tiket, perilaku main process Electron yang belum di-port). **Platform**: `Effect::Http` / `Input::HttpDone` / `HttpFailed` dengan `HttpFailure::{Unreachable, Dropped, TimedOut, Other}`; header rahasia `Sensitive`, `Debug` tidak pernah mencetak body (request/response) atau nilai header respons; `TicketScope::Launch`; `TicketFailed` bertipe (`TicketFailure::{Refused, ProfileNotServed, Unavailable}`); `Discovered` membawa `api_origin`. **Inti** (`hermes_gateway::rest`, `Gateway::request` → `GatewayEvent::Rest`): purpose + profil per tabel `gateway-ssh-clients.md` § Profiles seperti `nativeGrantPurpose`/`nativeGrantRoute`/`scopedProfileOf` (koleksi `/api/profiles/*` peka method, nama divalidasi sebelum mencetak); path digabung seperti `joinBackendApiUrl`; tiket baru per percobaan, dipindah ke efek dan tidak disimpan, hanya dikirim ke origin tempat ia diminta (gateway pindah → dibuang, cetak ulang); retry `withRetry` (maks 2, 200/400 ms; Unreachable semua verb, Dropped hanya GET/HEAD/OPTIONS, timeout/TLS/status tidak pernah); kanal tiket gagal → satu discovery ulang tanpa start (single-flight, menumpang discovery koneksi bila sedang jalan) lalu coba lagi; `profile_not_served` → cetak ulang tertunda dalam jatah retry; respons dibaca seperti `fetchJson`; `stop()` mengakhiri panggilan yang belum di kabel. **Driver**: reqwest 0.13 (HTTP/1.1, rustls + ring, `rustls-platform-verifier` = CA sistem), tanpa proxy, tanpa redirect, tanpa Origin, connect 10 s + deadline per permintaan (default 30 s), pool idle 4 s (< keep-alive uvicorn 5 s); klasifikasi error termasuk TLS bersarang dalam `io::Error`. Discovery yang kalah tidak lagi menjawab `Discovered` tanpa kanal tiket yang bisa dipakai. **Review Fable 5.2 high** (diferensial 54.824 kasus terhadap TS Electron asli: tidak ada kasus profil berbeda untuk purpose yang sama, tidak ada beda URL): 1 MAJOR diperbaiki (discovery REST yang tumpang-tindih dengan discovery koneksi meninggalkan kanal tiket rusak; tes driver dibuktikan merah sebelum perbaikan); MINOR diperbaiki: `stop` saat REST jalan, body/header respons di `Debug`, tiket tidak terikat instance, `profile_not_served` memicu attach, klasifikasi tiket lewat string. **Uji**: 24 tes unit inti (18 REST, 6 grant) + 2 platform, 7 tes driver HTTP (server lokal), 1 tes discovery tumpang-tindih; `f1-rest` terisolasi lulus: daftar profil, status, buat profil (`native-profile-create`), config profil bernama, ganti nama + hapus (`native-profile-registry`), tiket kedua kali → 401, tiket profil lain → 403 `profile_scope_mismatch`; F1 tetap lulus (seq 1..=421). Tidak ada perubahan dari spike di `~/.hermes`, job launchd, proses, atau direktori sementara |
| | Sisa dari bagian REST | belum | Unggah multipart dan unduhan ter-stream (timeout idle, bukan total); fan-out per profil dan profil ambient (butir 1–2 di `contract/rest-endpoints.md`) di lapisan model saat layarnya dibuat; discovery ulang REST masih bisa me-restart owner basi (paritas Electron `redialLocalGateway`); tes sertifikat tak tepercaya dan connect timeout di driver; vektor grant bersama dengan Electron (kini diferensial sekali jalan oleh reviewer) |
| 2026-11-30 | Remote URL: token dan OAuth loopback/PKCE | ✅ | **Dial** (`hermes_gateway::remote`, `Gateway::remote`): tanpa `attach`; `ws(s)://<host><prefix>/api/ws` + `?token=` (mode token) atau `?ticket=` yang dicetak lewat `POST /api/auth/ws-ticket` dengan `Authorization: Bearer` sebelum setiap dial (mode OAuth), persis `buildGatewayWsUrl`/`buildGatewayWsUrlWithTicket`; tanpa subprotocol (renderer memakai `new WebSocket(url)` polos, server tidak memilih subprotocol untuk kredensial query), tanpa Origin (gerbang origin server menerima Origin kosong); header tambahan koneksi di setiap request dan di upgrade. Kredensial tidak pernah ada di URL yang dibuat inti: `Effect::WsOpen` kini membawa `secret_query`/`secret_headers`. URL target wajib kanonis (skema/host huruf kecil, tanpa userinfo, query, atau slash akhir). Mint: 401 → satu rotasi paksa → mint lagi; 401 kedua atau 403 → `Status::SignInRequired` (tanpa retry, seperti latch reauth Electron); gagal lain 3 percobaan (250/750 ms, `withTransientRetries`) lalu backoff biasa. REST: `X-Hermes-Session-Token` (token) atau bearer (OAuth); 401 berstruktur dari gerbang auth → satu rotasi, kirim ulang hanya untuk GET/HEAD (`shouldReplayAfterCookie401`); 401 milik route tidak memicu rotasi; path tidak boleh keluar dari prefix URL. **OAuth** (`hermes_gateway::oauth`, portabel): PKCE S256 (vektor RFC 7636 B), `state` 24 byte dari platform (`LoginSeed`), probe `/api/status` (`native_pkce`), listener loopback `127.0.0.1:<ephemeral>/callback`, browser sistem, timeout 5 menit, permintaan non-callback (favicon) diabaikan, `state` beda → ditolak sebelum code ditukar, `POST /auth/native/token`. Token: satu flight refresh per gateway, rotasi paksa untuk token yang ditolak, refresh 401 → sign-in dibuang, 503/tak terjangkau/jawaban rusak → disimpan; perubahan eksplisit (sign-in mendarat, sign-out, adopsi) mengakhiri flight. **Store bersama sebagai efek** (`Effect::ReadSignIn`/`WriteSignIn`, dilayani `Driver::with_stores` lewat satu worker berurutan): sebelum refresh, inti membaca store (seperti twin Python): bila penulis lain (Electron/Webapp) sudah merotasi, set mereka diadopsi dan refresh token lama tidak pernah diputar ulang (penyedia mencabut seluruh sesi bila itu terjadi); rotasi/hapus hanya mendarat bila store masih memegang set yang diketahui (`Stores::rotate_sign_in`/`drop_sign_in`), selain itu set store menang; tulis gagal tidak mengubah pengetahuan itu; sign-in baru dihitung `Done` setelah tulisannya mendarat, dan ditolak bila entri di-re-point selama login (`issued_by`). Pesan error dari endpoint auth hanya menyebut status (body bisa menggemakan token). **Driver**: `wss` lewat tokio-rustls dengan verifier sistem yang sama dengan REST, koneksi per alamat (4 s, keluarga alamat berselang) agar AAAA mati tidak memakan 15 s; listener loopback (hanya 127.0.0.1, halaman tanpa hasil/token, `no-store`, `no-referrer`, batas head 16 KiB dan 10 s, ditutup saat `LoopbackClose`/drop driver); pembuka browser (`open`/`xdg-open`/`url.dll`, hanya URL http(s)); error reqwest tanpa URL. `hermes_native::remote::target` membangun target dari satu `DialSnapshot` (entri `cloud` ikut). **Review Fable 5.2 high**: 1 MAJOR diperbaiki (refresh dari set di memori tanpa membaca store → refresh token yang sudah dirotasi penulis lain bisa diputar ulang; kini store dibaca dulu dan tulisan bersyarat dilacak di inti); MINOR diperbaiki: retry REST setelah rotasi melaporkan 401 basi, rotasi pada 401 milik route, `set_tokens` dengan set yang sama membatalkan flight, body jawaban auth di pesan, skema huruf besar menurunkan `wss` ke `ws`, path keluar dari prefix, `stop()` tidak membatalkan sign-in, sign-out pada klien berhenti/status ganda, connect `wss` tanpa batas per alamat. **Uji**: 35 tes inti remote/OAuth (store tiruan bersemantik `Stores`), 7 tes integrasi terhadap gateway OAuth tiruan lokal (HTTP + WS satu port) dengan browser palsu yang mengikuti redirect ke listener: sukses → token di store bersama + Ready + REST bearer; `state` palsu → ditolak, tidak ada penukaran code; token kedaluwarsa → refresh lalu rotasi mendarat; bearer dicabut → 401 → rotasi → mint ulang; refresh token mati → keluar dari store; re-point selama login → ditolak, alamat baru tidak pernah menerima token; penulis lain merotasi → diadopsi tanpa replay; mode token. Driver: kredensial query + header sampai di upgrade; sertifikat self-signed ditolak untuk `wss` dan `https`; listener benar-benar tertutup. Store: rotasi/hapus bersyarat |
| 2026-11-30 | Spike S8 (cloud) | ⏸ ditunda | Pemilik fork tidak memakai Hermes Cloud. Dial entri `cloud` tersimpan memakai jalur OAuth native yang sama (server mengiklankan `native_pkce` bila ada provider interaktif) dan tercakup tes; penemuan agen (`GET {portal}/api/agents`) di Electron memakai cookie sesi portal Nous di `BrowserWindow`, tanpa jalur bearer yang diketahui, dan butuh akun Nous Portal untuk diuji. Dibuka lagi bila Hermes Cloud dibutuhkan |
| | Sisa dari bagian Remote URL | belum | Mode token dengan token yang ditolak terus dicoba ulang dengan backoff (belum ada status akhir); URL authorize lewat argv pembuka browser (terlihat `ps` di mesin multi-user; Electron memakai API LaunchServices); gateway lama yang mengiklankan `native_pkce` tetapi menolak provider password akan habis waktu 5 menit; uji TLS sukses (butuh CA tepercaya) dan uji silang rotasi bersyarat terhadap penulis Python/Electron |
| 2026-11-30 | SSH ke VPS (`gateway-ssh-clients.md`) | ✅ | **`hermes_native::ssh`**: `ssh` sistem (ikut `~/.ssh/config`, agent, ProxyJump) dengan socket ControlMaster milik app (`<root>/desktop-rune-ssh/<hash>.sock`, cadangan `/tmp/hermes-rune-ssh-<uid>` bila melebihi `sun_path`; direktori 0700 milik user, tanpa symlink), `BatchMode=yes` (tidak pernah meminta password), `StrictHostKeyChecking=accept-new` (kunci host berubah → ditolak permanen), keepalive 15 s, `ControlPersist=300`. Validasi target seperti Electron (tanpa opsi tersamar, password di kolom host tidak pernah ditampilkan, zona IPv6 dibatasi), `keyPath`, `port`, `remoteProfile` (`--profile`), `remoteHermesPath` (harus executable, tanpa fallback diam-diam) atau pencarian (`bash -lc 'command -v hermes'`, lalu lokasi installer). Perintah remote lewat `sh -c` dengan kutipan aman untuk fish; aturan environment sama dengan lokal (`env -i` / `env -u`). Exit 255 = kegagalan `ssh` sendiri (diklasifikasi: kunci host berubah/ditolak permanen, tak terjangkau dapat dicoba lagi), bukan Hermes lama. Klasifikasi pesan error seperti `classifySshError`. Pemegang master dihitung per control path: koneksi yang berakhir tidak memutus master koneksi lain. **Driver** (`Driver::with_ssh`): `HermesCommand` dengan `SshLink` menjalankan `attach`, `tickets --probe/--serve` dan restart owner basi lewat satu kanal; probe sekali per master (aturan klien 1; Hermes tanpa `tickets` → permanen "jalankan `hermes update`", jalur lama `serve --isolated` tidak di-port); sesi layanan Windows → `attach` tanpa `--start` (aturan 2); host tanpa purpose `interactive` → socket memakai tiket `attach` (aturan 4), tanpa `native-profile-registry` → `profile` tidak dikirim; port gateway di-forward ke port bebas `127.0.0.1` di Mac dan `Discovered` menyebut port lokal itu; forward yang diingat dites dulu sebelum dipakai ulang; master yang mati (jaringan putus) dibuka lagi oleh discovery berikutnya lewat backoff yang sudah ada, dengan forward dan kanal tiket baru; restart owner basi memakai profil owner, bukan `remoteProfile` koneksi. **Review Fable 5.2 high**: 4 MAJOR diperbaiki (host tanpa `interactive` tidak bisa reconnect; restart owner basi dengan `--profile` ganda; memo forward tanpa cek dan `Drop` yang mematikan master koneksi lain; spike menerima host macOS yang tidak bisa dibersihkan) dan MINOR (kanal tiket mati setelah master hilang, balapan `ensure`, gerbang host tak didukung terlewati saat retry, probe tidak pernah diulang, exit 255 diklasifikasi lewat SSH, kutipan fish, zona IPv6, `kill_on_drop` operasi kontrol, klien Windows ditolak jelas; spike: pembersihan lewat `/proc` environ/cwd dengan path ter-anchor, fingerprint unit dengan state/MainPID dan unit file, mock tidak menahan kanal, timeout sweep, `gateway stop` benar-benar dijalankan). **Uji**: 8 tes integrasi dengan `ssh` palsu (menjalankan skrip remote secara lokal, forward lewat proxy) dan `hermes` palsu: kontrak lengkap lewat satu kanal, host tanpa `interactive` (termasuk reconnect), sesi layanan Windows, Hermes lama, kanal hilang lalu pulih, kunci ditolak / Hermes tidak ada, restart owner basi dengan `remoteProfile`, dua koneksi berbagi master; unit test validasi, kutipan, klasifikasi, opsi. F1 lokal tetap lulus |
| | Sisa dari bagian SSH | belum | Klien Windows (OpenSSH Windows tanpa ControlMaster; Electron memakai satu `ssh` per operasi dan anak `ssh -N -L`); host Windows (`uname` menolaknya, sehingga aturan klien 2 belum teruji nyata); jalur lama `serve --isolated` untuk Hermes tanpa `tickets`; gerbang update di sisi host (`.hermes-update-in-progress`, kini hanya pagar CLI host); watchdog remote untuk perintah sekali jalan yang habis waktu (`withRemoteTimeout`); sidik konfigurasi `~/.ssh/config` di hash control path; probe ulang saat `code_sha` host berubah; F1 lewat SSH di CI (butuh host SSH) |
| 2026-11-30 | Ketahanan: journal input dan identitas klien | ✅ | **Platform**: efek KV generik (`KvPut` / `KvDelete` / `KvList` → `KvDone` / `KvListed`, nilai `Sensitive`), siap dipetakan ke IndexedDB di web. **Inti** (`hermes_gateway::journal`, `Gateway::with_journal` / `submit` / `load_journal` / `retry_submission` / `discard_submission`): tiap input punya `input_id` sendiri; request `prompt.submit` persis (id termasuk) ditulis durable dulu, baru dikirim setelah store menjawab; tulis gagal → tidak dikirim. Dihapus hanya oleh receipt yang merupakan admisinya (`admission_id`, `ref.session_id` sama, status queued/started/terminal/unknown; `voice_stopped`), atau `admission_conflict` pada `request_id` saat retry (admisi asli berlaku). Putus/timeout → `Uncertain` (mungkin sudah diadmisi): tidak pernah dikirim ulang sendiri, hanya lewat retry eksplisit byte demi byte; penolakan authority yang menyebut alasan → `Refused` (pasti belum diadmisi, disimpan untuk retry/discard); konflik pada kiriman pertama = id dipakai ulang → `Refused`. Yang pasti belum pernah keluar (diketik saat terputus, atau saat sesi sedang di-resume setelah reconnect sehingga gateway akan menolaknya) → `Deferred`, terkirim sendiri begitu tersambung / sesi ter-subscribe lagi. Entri sisa crash dimuat saat start (`Loaded`, entri rusak bisa di-discard). Entri yang sedang dihapus tidak dihidupkan lagi oleh load yang balapan; hapus gagal → `StoreFailed` (retry nanti hanya mengulang receipt admisi yang sama). Server men-dedupe secara durable per (principal, sesi, request id) dengan digest payload (SQLite, tahan restart owner; principal = uid OS lokal / subjek login remote), jadi pesan tidak hilang dan tidak diadmisi dua kali. **Native**: `hermes_native::kv` satu file per kunci (nama hex, kunci ≤ 64 byte), temp 0600 → fsync → rename → fsync direktori, direktori 0700, worker berurutan (panic tetap dijawab gagal); temp basi (> 1 jam) dibuang; `app_data_dir`; `Driver::with_kv`. **Identitas**: `GatewayConfig::desktop(version)` mengumumkan `client.capabilities {client: {kind: desktop, name: hermes-desktop-rune, version}}` (versi disaring ke karakter label yang diterima); `Gateway::create_session` selalu `source: "gui"` dan mewajibkan `request_id`. **Uji**: 12 tes jurnal inti (urutan jurnal → kirim, retire hanya oleh receipt, tulis gagal, putus → uncertain tanpa kirim ulang otomatis, retry identik, receipt sesi lain, refused/conflict, load sisa crash + entri rusak, terputus → deferred → terkirim saat tersambung, ditahan selama resume setelah reconnect, load yang balapan dengan penghapusan, konflik pada kiriman pertama, identitas + `gui`), 2 tes KV. **`f1-journal`** terhadap gateway sungguhan terisolasi, proses klien dimatikan (`exit` dari dalam event loop, tanpa destructor) di dua titik: *before-send* (jurnal durable, frame belum keluar) → transkrip 0 → 1 setelah retry; *after-send* (frame sudah keluar, receipt belum dibaca) → transkrip sudah 1, retry dijawab receipt admisi yang sama (`terminal`), tetap 1; jurnal kosong sesudahnya. **Review Fable 5.2 high**: 0 MAJOR (tidak ada jalur hilang/ganda); MINOR diperbaiki: kiriman setelah reconnect ditolak karena sesi belum di-resume, penolakan pasti dan "belum terkirim" dilaporkan sebagai uncertain, load balapan dengan penghapusan, konflik pada kiriman pertama dianggap admisi, batas panjang kunci, listing menghapus temp penulis lain / gagal karena satu entri hilang, entri rusak tak bisa dihapus, kegagalan store diam, panic worker, teks di `Debug`, validasi versi identitas, spike mengasersi jumlah file jurnal |
| | Sisa dari bagian Ketahanan | belum | Pemanggil yang memakai `Gateway::call("prompt.submit")` langsung melewati jurnal (didokumentasikan; UI Fase 2a memakai `submit`); jurnal per store, bukan per principal (ganti akun di koneksi remote = identitas baru bagi server); backend lama tanpa `input_id` (jalur legacy) belum didukung; crash saat menulis jurnal / antara receipt dan hapus / restart gateway di antara kirim dan retry belum diuji end-to-end (dijamin oleh dedupe server dan urutan tulis) |
| 2026-11-30 | Log ke `desktop.log` dan panic hook | ✅ | **`hermes_native::logging`**: file yang sama dengan Electron, `<root Hermes>/logs/desktop.log` (dibaca `hermes logs desktop` / `hermes debug share`), baris bertag `[rune]` dengan stempel waktu lokal bentuk `asctime` Python dan nama level Python (`WARNING`; `trace` → `DEBUG`) sehingga `--since`/`--level` bekerja; satu event = satu baris (line break di-escape, tidak bisa memalsukan baris). Rotasi `planLogRotation`: 10 MiB, cadangan `.1`–`.3`, lebih dari 40 MiB dibuang semua; mengikuti rotasi oleh Electron (Unix: buka ulang saat path menunjuk inode lain; Windows: buka per baris seperti Electron). File dibuat 0600. **Rahasia**: tipe `Sensitive` di semua efek/input; lapisan terakhir `redact` di setiap baris (query/fragment/form `token`, `ticket`, `code`/`state` OAuth, header Authorization/Cookie/session-token/tiket/CF-Access/API key termasuk bentuk tuple `Debug`, Bearer ≥ 16 karakter, subprotocol tiket, field JSON mentah maupun ter-escape `Debug`, userinfo URL, kunci `sk-`, password setelah `user@host:` selain port) tanpa merusak teks biasa (port, kode error JSON, "bearer token"). **Trace tungstenite**: filter per-layer tidak pernah menerima event `trace` dari target `tungstenite*`, dan jembatan `log`→`tracing` dibatasi `debug` (dengan petunjuk level maksimum). **Panic hook**: menulis thread, lokasi, pesan, backtrace langsung ke file + sync (redaksi di luar lock, `try_lock` agar panic saat menulis log tidak deadlock, jatuh ke stderr), lalu hook default; proses tidak dimatikan dari hook (pemulihan `catch_unwind`/task tokio, guard lock store, pemulihan device-loss GPU Rune tetap jalan); panic fatal mengakhiri proses secara normal setelah tercatat. **Inti** hanya memakai fasad `tracing` (status koneksi, event jurnal input, sign-in), tetap lolos check-portable. **App**: `hermes-desktop` memasang logger di `main` (tidak untuk render headless `--snap`/`--tree`/`--script`). Ekor stderr CLI lewat SSH disaring dari URL sekali-pakai. **Uji**: rotasi, 22 bentuk kredensial + teks biasa yang tidak boleh berubah, `Debug` efek/input berisi rahasia di level trace, trace handshake tungstenite (lewat `tracing` dan lewat `log` dengan level `log` dipaksa trace), JSON ter-escape, upaya memalsukan baris, rotasi oleh penulis lain (rename + tulis baru), proses anak dengan logger global: panic tercatat (lokasi, redaksi), dipulihkan, proses berlanjut, record `log` mempertahankan target. **Review Fable 5.2 high**: 1 MAJOR diperbaiki (`exit` di panic hook mematikan panic yang sengaja dipulihkan); MINOR diperbaiki: JSON ter-escape, celah/false positive redaksi, rotasi di Windows, target record `log` hilang, tes yang membuktikan lebih sedikit dari namanya, nama level, petunjuk level, urutan init dan kegagalan startup, baris multi-line, redaksi di bawah lock, ekor stderr SSH |
| | Sisa dari bagian Log | belum | `Debug` `WsSendText`/`WsText`/`WsBinary` masih mencetak isi frame (belum ada yang mencatatnya; ubah ke panjang saja sebelum ada); file yang dibuat Electron tetap 0644 dan `logs/` 0755; dua penulis yang merotasi bersamaan bisa menggeser satu generasi (sama seperti Electron) |
| | Impor store v1 | — | Impor store v1 dari userData Electron tetap tugas Electron |
| 2026-11-30 | Kontrak: control socket + fixture (Prompt 7) | ✅ | `hermes_gateway::control` (inti): request `resolve-profile`/`session-ticket` publik dan klasifikasi balasan (`Grant` dengan tiket `Sensitive`, `Endpoint`, `NotAttachable`, `Legacy`, `Refused`, `Invalid` untuk balasan request lain). `hermes_native::control` (POSIX): rendezvous seperti `connect_private` (home ditulis seperti `Path.resolve` lewat `reserved_home`, port `posixRealpath`: symlink diikuti, ejaan huruf dipertahankan; home/socket/pointer/direktori fallback milik user dan privat, pointer dibuka `O_NOFOLLOW|O_NONBLOCK` ≤ 4096 byte, uid peer dicek setelah connect, socket sisa = tidak ada gateway, home group-writable → `NeedsCli`), fallback profil → root saat `profile_mismatch`, retry tanpa `restart_wait` untuk owner lama. **33/33 vektor** lolos tiga kali: di inti (6 request persis, 20 outcome, 13 vektor server menolak), dan live terhadap `GatewayControlServer` asli lewat socket langsung dan lewat pointer `gateway.sock.path` (`tests/control.rs` + `control_server.py`, `TMPDIR`/`HOME` sementara; CI macOS/Linux memasang dependensi dasar persis seperti `uv.lock`). Fixture rekaman dan keputusan field wajib: lihat log Fase 0 (5c). Review Fable 5.2 high: 3 MAJOR diperbaiki (ejaan `canonicalize` ≠ `Path.resolve` di volume case-insensitive; cakupan fixture yang dulu terisi hasil kosong; union `Other` yang tak bisa gagal) plus MINOR (varian `NeedsCli`, harness bocor saat gagal dan umask 002, cabang fall-through/retry/penolakan FIFO-pointer besar-direktori fallback terbuka-socket 0644-symlink kini teruji, pemicu CI, balasan mentah `Sensitive`, batas 4096/NUL, nama payload inline `…Inline`) |
| | Sisa dari bagian Kontrak | belum | (Fixture kini direkam dua kali: dari checkout ini dan dari Hermes terpasang v0.23.4, lihat baris Prompt 8.) 7 event + 5 server-request di atas belum punya frame nyata (approval/clarify untuk viewer GUI perlu tipe tangan di Fase 2a); `clarify.lock` pada kartu satu pertanyaan menjawab `expired` (kunci untuk panel batch); `hermes_native::control` belum dipanggil driver (Fase 2a: attach lokal tanpa CLI); Windows (named pipe) tidak dilayani |
| 2026-11-30 | **Verifikasi "Selesai jika" Fase 1 (Prompt 8)** | ✅ **Fase 1 selesai** | Bukti per syarat. **(1) 33 vektor + fixture:** 33/33 di inti dan live terhadap `GatewayControlServer` asli (socket langsung + pointer), juga di CI Linux; fixture kini **dua rekaman** yang keduanya lolos parse: dari checkout ini sebagai gateway (`recorded.json`, upstream `64a0dbbc`, 281 frame) dan dari Hermes terpasang v0.23.4 (`recorded-v0.23.4.json`, kompatibilitas mundur). **(2) Gateway sungguhan, `HERMES_HOME` sementara:** `f1-gateway` (prompt → stream → socket diputus → replay: seq 1..=422 tanpa celah/ganda, 27–36 delta di-replay, sesi di-resume, tanpa replay gap) dan `f1-journal` (crash sebelum kirim: 0 → 1 setelah retry; crash sesudah kirim: 1 → 1, journal kosong) lolos terhadap Hermes terpasang **dan** terhadap checkout ini; keduanya kini dijalankan **di CI Linux** terhadap checkout (dependensi dari `uv.lock`). **(3) Store bersama dengan Electron:** `tests-js/electron-store.test.ts` menjalankan modul store Electron asli (`gateway-connections-store.ts`, `native-token-store.ts`, `ui-preferences.ts`) dan `hermes_native::store` (lewat `spikes/gate` `f1-store`) pada file yang sama: daftar impor v2 dengan envelope `safeStorage` tersegel, entri karantina, sign-in OAuth dan preferensi muncul di Rune dan bisa di-dial, membaca tidak mengubah satu byte pun; setelah Rune menulis (2 simpan, sign-in, last-used, preferensi), file diperiksa **sebelum** Electron membacanya (semua key termasuk `importNotices` utuh, envelope tersegel byte-identik), Electron membaca semuanya lalu menulis lagi dan Rune membaca balik; Rune menunggu lock yang dipegang Electron dan menyerah tanpa menyentuh file bila lock dipegang > 3 s. 3/3 lolos, plus 138 tes store Electron yang sudah ada; job CI `electron-store`. **(4) Lewat SSH ke host uji** (`ubuntu@43.134.18.213`, terisolasi di `~/hermes-rune-test-<pid>`, layanan produksi diverifikasi tidak berubah): `f1-gateway --ssh` (seq 1..=421, 65 delta di-replay) dan `f1-journal --ssh` (mode baru: gateway di VPS, klien yang crash berjalan lokal lewat ControlMaster yang sama; kedua titik crash lolos) — store dan control socket bersifat lokal, tidak berlaku lewat SSH. **Review akhir Fable 5.2 high untuk seluruh Fase 1** (1 BLOCKER bukti, 2 MAJOR yang ia reproduksi) diperbaiki: gateway remote tanpa `session_authority` (dashboard berdiri sendiri, dispatcher lama yang mengabaikan `input_id` sehingga retry menjalankan prompt dua kali) kini ditolak dengan `Status::Failed`; input yang diketik saat terputus kini terkirim **dalam urutan ketik** (`seq` monoton, disimpan di entri journal, entri lama terbaca sebagai 0) bukan urutan `input_id`; `session.replay_gap` menandai sesi sedang di-resume sehingga input menunggu; exit 255 SSH diklasifikasi sebelum cabang memo (kunci host berubah → permanen, bukan "Hermes lama"); stderr `attach` lewat `stderr_tail`; `display.install.sudo` di allowlist dan uji server-request di level gateway (muncul, dijawab sekali, dijawab lagi setelah reconnect); redaksi log untuk bentuk Debug `serde_json::Value`; `RestError` hanya menampilkan pesan server, bukan body; dokumentasi `Driver` 1:1 dengan `Gateway` |
| | Insiden `~/.hermes` (dipulihkan) | — | Vitest Electron tanpa `HERMES_PYTHON` memprovisikan lingkungan dev ke `~/.hermes` (829 MB). Dengan izin pemilik dihapus kembali (install checkout, tool `just`, receipt pm, lock), `tools/facts.json` dikembalikan ke pemilik `b108fe48…` saja, `latest.json` dipulihkan dari arsip update 25 Nov. Sejak itu vitest selalu dijalankan dengan `HERMES_PYTHON` + `HERMES_HOME` sementara; `tests-js` punya konfigurasi vitest sendiri tanpa global-setup itu |
| | Sisa Fase 1 → Fase 2a | ✅ sebagian (Fase 2a Prompt 1) | Dari review akhir, dikerjakan sebelum/di awal Fase 2a: kode tutup 1013/4403 tidak sampai ke klien (gateway menolak sebelum upgrade → `HTTP 403`; sama dengan Electron) sehingga gateway yang selalu menolak dan token remote yang ditolak berputar di `Reconnecting` selamanya — perlu batas penolakan berturut-turut → `Failed`/`SignInRequired`; tulis rotasi token yang gagal tidak diulang (store dari Hermes lebih baru: refresh jangan dibelanjakan bila store tidak bisa ditulis); server-request yang tidak dikenal UI perlu ditolak otomatis (klien mengiklankan `server_requests: true`); deadline call ikut menghitung waktu tidur (setelah sleep > 120 s, call yang sedang jalan langsung timeout, `prompt.submit` jadi `Uncertain`); `GatewayEvent`/`Output`/`WsText` Debug mencetak frame utuh (belum ada yang me-log-nya); beberapa tes lemah (`tests.rs` replay error tanpa frame parkir, grace `discover.rs`, timer 30/60 ms di `driver_ws.rs`, `ssh` palsu tanpa master sungguhan, 5 dari 10 file tes native tidak jalan di Windows); NIT: id koneksi di luar `[A-Za-z0-9._-]` membuat semua submit `NotSent`, `tokenPreview` di Debug `DialSnapshot.entry`, `HermesCommand.env` jadi argv lewat SSH. CI macOS GitHub tidak mendapat runner (dibatalkan 3×); bukti macOS dari Mac lokal |

### Log kemajuan Fase 2a

Prompt per bagian: `FASE2A-PROMPTS.md` (9 prompt, satu per sesi).

| Tanggal | Langkah | Status | Catatan |
|---|---|---|---|
| 2026-11-30 | Rencana prompt Fase 2a | ✅ | 1 pembukaan + sisa Fase 1 (batas penolakan, tolak otomatis server-request, deadline sadar-tidur, retry tulis rotasi, Debug frame, tes lemah, allowlist 2a); 2 `hermes-model`; 3 jembatan runtime + pemilih/status koneksi; 4 daftar sesi + transcript; 5 composer + kirim lewat journal; 6 approval/clarify/secret/sudo; 7 Settings ke Webapp + aksesibilitas D12 + golden di CI; 8 build macOS bertanda tangan + cek update manual (butuh keputusan D9); 9 penutupan (dogfooding harian dengan VPS) |
| 2026-11-30 | Prompt 1: pembukaan + sisa Fase 1 | ✅ | **Referensi beku Fase 2a: `main` `64a0dbbc`** (sumber perilaku: `apps/desktop/src` api/canonical-*.ts + tesnya, store/, components/chat, app/chat). **Penolakan upgrade:** driver melaporkan `Input::WsRefused { status }`, proto meneruskannya di `Disconnected.refused`, gateway berhenti di `Failed` hanya bila ≥ 20 penolakan 401/403 beruntun **dan** berlangsung ≥ 10 menit (gateway yang start/restart/menunggu turn menolak dengan 1013 → 403 yang sama, jadi penolakan singkat ditunggu; Electron mencoba ulang tanpa batas); pesan menyebut kemungkinan token salah untuk koneksi token. **Server-request yang tidak ditangani UI** (`GatewayConfig::server_requests`; desktop: approval, clarify, sudo, secret, display.install.sudo) dijawab segera: 4404 (abstain, window lain seperti Electron masih bisa menjawab) bila backend menghitung abstain, `-32601 no handler for server request` (seperti Electron) bila tidak; juga saat masih connecting. **Deadline setelah tidur:** call yang menunggu melewati sleep mendapat satu perpanjangan tenggat heartbeat (45 s); call yang dikirim setelah bangun tidak. **OAuth:** store token dari Hermes lebih baru tidak pernah memicu refresh (`SignInRead.read_only`, `Stores::tokens_read_only`; access token dipakai sampai benar-benar kedaluwarsa, sign-in tidak dibuang); tulis rotasi yang gagal diulang ≤ 3× dengan `replaces` yang sama. **Log:** `Frame`/`FrameBytes` (WsText/WsSendText/WsBinary), `GatewayEvent`, `EventFrame`, `hermes_proto::Event`, dan `data` di `RpcError` hanya mencetak bentuk/panjang. **Replay:** replay yang gagal atau timeout kini melaporkan `ReplayGap` (sebelumnya rentang yang hilang tidak dilaporkan; ditemukan oleh tes yang diperkuat). Tes diperkuat: frame terparkir saat replay gagal, akhir grace marker update, timer > 1 s dan timer yang dipasang ulang. **Kontrak 2a:** event `approval.request/settled`, `clarify.request/settled`, `session.updated`, `session.replay_gap`, `agent.step` diketik manual (`hermes_wire::manual`, dicek terhadap kedua rekaman tanpa key tak dideklarasikan); allowlist + `image.attach_bytes`, `file.attach`, event `agent.print`; rekaman ulang (checkout `main` dan v0.23.4) kini mencakup lampiran. Temuan rekaman: di session authority `image.attach`/`pdf.attach` menjawab "session not found" dan `session.title` `-32601` — tidak di-allowlist, dipatok sebagai `UNSERVED`. Review Fable 5.2 high: 2 MAJOR diperbaiki (token remote menyerah ±1,5 s saat restart → kini berbasis waktu; `-32601` otomatis membunuh request yang bisa dijawab window lain → kini 4404) dan MINOR (gap saat timeout, perpanjangan hanya untuk call sebelum tidur, `Debug` data error dan event kanal, tes respond saat connecting, tes nama field event manual, `replaces` tetap saat retry). Sisa: payload bertipe (mis. `command` approval) masih derive `Debug` penuh — belum ada yang me-log-nya |
| 2026-11-30 | Prompt 2: `hermes-model` | ✅ | **Crate baru `crates/hermes-model`** (portabel, lolos check-portable): `step(&mut State, Event) -> Vec<Command>`, tanpa IO/jam/id sendiri. **State:** koneksi (yang terakhir dipakai bila masih bisa, sekali), status gateway, daftar sesi (dibaca satu per satu, flag dirty, baris rusak disisihkan lewat `hermes_wire::rows`), sesi terbuka (info di-merge, revisi, todos, usage, prompt approval/clarify, `version`), draf, input jurnal (`Sending`: Journaling/Deferred/Admitted/Uncertain/Refused/NotSent), `recovered` + `unreadable` dari jurnal, server request (sudo/secret/display.install.sudo). **Identitas & generasi:** setiap jawaban bertag epoch koneksi + generasi; `Command::Connect{epoch}` dan `Event::Gateway{epoch}` memagari event gateway lama setelah pindah koneksi. **Transcript** (`transcript.rs`, aturan React `use-message-stream` + `hydration.ts`): baris ber-`RowId` stabil, identitas segmen UTF-16, interim, completion otoritatif (interrupted tidak memendekkan), tool via `tool_call_id` + `effective_tool_call`, settle saat `running:false` lalu baca ulang, prompt klien lain dari `pending`, input sendiri antre di bawah turn berjalan lalu masuk saat `message.start`. **Snapshot di tengah turn** dicangkok: baris turn yang sudah ditulis store mengambil id/state baris live (tidak ganda); event yang tiba selama baca disimpan dan yang `seq`-nya setelah `last_sequence` diterapkan ulang di atas snapshot. **Debug** `Command`/`Event`/`State` hanya bentuk (jawaban sudo/secret, draf, prompt tidak pernah tercetak). **Gateway:** pergantian `replay_epoch` me-resume sesi untuk snapshot penuh, juga saat resume caught-up (`omit_messages`) sedang berjalan. **Tes:** 49 unit (terjemahan kasus React + regresi tiap temuan review, masing-masing dibuktikan merah dengan mutasi) + pemutaran ulang `recorded.json` dan `recorded-v0.23.4.json` lewat `step`: urutan selang-seling user/balasan/gagal/tool harus sama dengan `session.resume` terakhir, lalu snapshot itu sendiri dimasukkan sebagai `Resumed` tanpa baris ganda. **Temuan rekaman:** penyelesaian antrean yang dibatalkan menutup balasan berjalan; lanjutan steer tanpa `message.start`; `"\n\n"` di awal gelembung; tool tertunda tampil sebagai `tool_call`; turn yang ditolak disimpan hanya paragraf terakhir (`failed_turn`). **Review Fable (2 putaran):** putaran 2 menemukan 6 MAJOR (reasoning terpisah di turn ke-2, snapshot mid-turn ganda, snapshot lebih lama menimpa frame, pembatalan admission-only dianggap akhir turn, rahasia di Debug, event gateway lama setelah pindah) + 9 MINOR (gap tanpa baca ulang, baca gagal tanpa retry, jurnal bocor/hilang, NotSent membuang teks, pagar generasi `running:false`, final setelah reasoning+tool, frame setelah turn, request sudo/secret melewati turn, penjaga `resuming` di gateway): semua diperbaiki. **Sisa ke prompt berikutnya:** steer dari klien lain tampil setelah baca ulang (tak ada event pembawa teks); unwatch/create/interrupt/steer/cancel/`prompt.resolve_unknown`; input yang masih `Journaling` saat pindah koneksi (event gateway lama dipagari epoch): bila tulis jurnalnya jadi, ia muncul sebagai `recovered` saat koneksi itu dibuka lagi, bila gagal teksnya hilang; ditangani di Prompt 3 bersama jembatan runtime yang memutuskan nasib output gateway lama; profil di `Watch`. |
| 2026-11-30 | CI Prompt 2 (run 46420384025) | ✅ (macOS lokal) | ubuntu, windows, portable, store-compat hijau di GitHub. Job macOS dibatalkan 3× tanpa langkah: anotasi GitHub "not acquired by Runner even after multiple attempts" + "capacity constraints" untuk macOS arm64 (antre ±15 menit lalu batal). Atas permintaan pengguna, langkah job macOS dijalankan di MacBook M5 pengguna (macOS 27.2 arm64) pada worktree bersih commit `611c5026c5`: `rustup toolchain install`, Python 3.14 dengan dependensi `uv.lock`, `cargo clippy --workspace --all-targets --locked -- -D warnings` bersih, `cargo test --workspace --locked` keluar 0 (402 lolos, termasuk vektor control-socket). Ditemukan sisa `$TMPDIR/hermes-f1j-52971` dari uji `f1-journal` pukul 17:57 (pemasang plugin latar belakang menulis setelah pembersihan `Isolation` menyerah); dihapus. |
| 2026-11-30 | Prompt 3: jembatan runtime, pemilih + status koneksi | ✅ | **Jembatan** `platform/native/src/bridge.rs` (pola S1): thread `hermes-bridge` dengan runtime tokio memegang satu `Driver` + `Gateway` per koneksi aktif; event jadi `hermes_model::Event` di `Queue` yang membangunkan UI sekali per batch; `Command` model lewat channel; jawaban call kembali sebagai `Answered` dengan `Tag`-nya; tiap event membawa epoch `Connect`-nya. `Connect` menghentikan pasangan lama dulu (`Gateway::stop`, drop driver). Lokal: `with_local` (`resolve_hermes`); SSH: `SshEntry::from_entry` + `with_ssh`; remote/cloud: `remote::target` + `Gateway::remote` (sign-in OAuth dari store token bersama); journal per koneksi (`journal-<id>`). Registry dibaca saat mulai dan setiap file berubah (cek tiap 2 s; gagal dibaca: dicoba lagi), `launchMode` (`last-used`/`primary`) memilih koneksi awal; `lastUsed` ditulis hanya untuk pilihan pengguna (`Connect.remember`) dan baru setelah Ready (Electron menyimpan sumber yang berhasil). "Try again" (`Command::Reconnect`) membangun ulang dari store bila koneksi gagal dibangun, gagal permanen, atau perlu login; tanpa koneksi, `Call` dijawab gagal dan `Submit` jadi `NotSent`. Penolakan server request = `fail` (-32603), bukan `decline` (4404). **UI** `hermes-ui` (`App` + trait `Port`, `connection.rs`): pemilih (lokal + tersimpan; token tersegel di keychain Electron tampil nonaktif dengan alasannya; catatan bahwa koneksi baru ditambah lewat app Hermes), panel status: start dingin (bisa semenit), menghubungkan, terhubung, reconnect (putus setelah pernah tersambung vs masih mencoba sejak awal, dengan alasan terakhir), update, perlu login, gagal (Try again + Open the Hermes app). **App** `apps/hermes-desktop`: `setup` menyalakan jembatan (`rune::orderly_exit` agar keluar menutup socket dan master SSH), `poll` menguras antrean; run headless (`rune::is_headless`) dan `--scene` tidak terhubung ke apa pun; 11 scene fixture (light, dark, loading, starting, connecting, ready, reconnecting, updating, sign-in, failed, picker), dicek dengan `--snap`. **Tes:** 7 unit jembatan (satu wake per batch, tag/epoch, daftar koneksi + launch mode + token tersegel, perintah tanpa koneksi, try again membangun ulang dari store, registry berubah sampai ke pemilih, `lastUsed` tidak ditulis saat gagal), 5 tes UI (Runtime headless: teks status, tombol, pemilih); **`f2-bridge`** (terisolasi: HERMES_HOME/HOME sementara, LLM tiruan): app terhubung dan sesi tampil (2,0 s), proses gateway di-`kill -9`, status putus → start ulang → terhubung lagi sendiri (2,7 s) dan sesi didaftar ulang, 8 wake untuk 243 frame; tidak ada sisa direktori, proses, atau job launchd. **Review Fable:** 3 MAJOR (try again mati setelah login ulang dan setelah koneksi gagal dibangun, registry dibaca sekali) + 8 MINOR (`lastUsed` saat dial, quit tanpa drop, teks status menyesatkan, deteksi headless sempit, `decline` untuk penolakan, `open` dan id bundel, pengujian lemah): semua diperbaiki kecuali `defaultRoute` Electron (state privat userData Electron, di luar cakupan). **Sisa:** login OAuth di dalam app (sekarang lewat app Hermes); tidur/ganti jaringan bergantung pada jam sadar-tidur dan heartbeat driver (belum diuji dengan tidur sungguhan); dua entri SSH ke host yang sama (urutan `-O exit` vs `ensure`) belum diuji; pesan yang dikirim melintasi crash gateway lewat jembatan diuji di Prompt 5 (composer). |
| 2026-11-30 | Prompt 4: daftar sesi, transcript, ganti judul/arsip, model | ✅ (CI GitHub menunggu runner macOS) | **Protokol (dibaca dari server, bukan ditebak):** `session.list` kanonik bawaannya hanya sesi *live*; daftar tersimpan butuh `scope:"stored"` dengan `limit` 1..200 dan `cursor` (`next_cursor` null bila habis), `picker:true` untuk kedua cakupan; rename = `session.mutate {operation:"rename", payload:{title}}`, arsip = `{archived}`, model = `{model, provider}` + `expected_generation` + `confirm`; semuanya dengan `expected_revision` dan `request_id`. **Model (`hermes-model`):** `sessions.rs` (live + stored digabung, pinned dulu lalu aktivitas terbaru; halaman 40 seperti Electron, "load more" lewat kursor; satu refresh dalam satu waktu; refresh membaca sebanyak baris yang tampil (maks 200) dan baris di luar jendela tetap; "load more" yang diminta saat refresh dibaca sesudahnya; refresh gagal mempertahankan baris dan menyebut sebabnya; sesi tersimpan tanpa pesan dan run cron tidak ditampilkan) dan `edits.rs` (request id dipertahankan untuk retry persis; pensiun bila ada edit lain atau revisi lebih baru, seperti `retireMutations`/`retireSupersededMutations` Electron; fence dari penolakan diadopsi tanpa mundur; pick model dicoba ulang sekali pada fence baru hanya bila masih pick terkini; rename/arsip tidak pernah dicoba ulang otomatis; model mahal: `confirmation_required` + token sekali pakai, konfirmasi mengirim ulang pilihan pengguna dengan token, diminta dua kali = gagal; pick saat turn berjalan: hasilnya datang lewat `session.updated` di batas turn (konfirmasi/ditolak) dan ditampilkan; struk dipakai: judul tersimpan, `execution_generation`). Id baris transcript dipertahankan lintas baca ulang. **UI (`hermes-ui`):** sidebar `virtual_rows` (titik hijau bila berjalan, baris aktif, "Load more"/galat/coba lagi), header (judul bisa diganti di tempat, pil model, arsip), banner (event terlewat, baca gagal + coba lagi, edit bekerja/gagal/ditunda), todo, transcript `virtual_rows` + `stick_bottom` yang kuncinya per sesi (sesi lain mulai di ujungnya sendiri): bubel pengguna, balasan Markdown streaming dengan blok kode ter-highlight (rune-kit), penalaran terlipat, pil tool (berjalan/selesai/gagal/berhenti, bisa dibuka: argumen dan hasil monospace, dipotong 4.000 karakter), notice, input antre dengan Kirim ulang/Buang, baris status turn (menyiapkan tool, status gateway, menunggu jawaban). Menu model (katalog `model.options`, provider belum login tampil nonaktif) dan dialog konfirmasi model mahal (fokus awal di "Keep current model"). Jendela sempit (< 720 pt): daftar dan sesi bergantian dengan tombol kembali; semua kontrol tetap terjangkau di 390 pt. **Tes:** model 71 unit (tiap perbaikan review punya tes; delapan mutasi pertama semuanya merah), UI 20 tes pada `Runtime` headless, 25 golden macOS (`cargo xtask golden`, 960×640 dan 390×700 untuk 6 scene, dikunci ke macOS), anggaran S3 pada layar sungguhan (`f2-transcript`, release, 2.000 pesan dari state model asli: paint pertama 25 ms termasuk hidrasi, scroll p99 0,34 ms, lompat ke pesan pertama dan balasan streaming tanpa frame > 1,1 ms, 37 MiB; gerakannya diverifikasi: viewport benar-benar naik, sampai baris 0, dan baris streaming terpasang); anggaran itu menjadi langkah CI Linux (batas 50 ms untuk runner bersama). **Uji terisolasi `f2-bridge`** terhadap gateway sungguhan: baca sesi tersimpan, rename (diterima dengan revisi dari server), daftar membaca judul baru, `model.options`, pick model saat ini, arsip (hilang dan tetap hilang setelah refresh). **Review Fable (high):** 4 MAJOR (request lama diputar ulang dan ditampilkan terapan; pick model tertunda hilang diam-diam; panel terpotong < 700 pt; scroll sesi lama terbawa ke sesi lain) + 13 MINOR (konfirmasi mengirim target hasil resolusi, state daftar salah, edit pada tampilan gabungan dibatalkan merge berikutnya, refresh memotong > 200 baris dan menelan "load more", pinned tidak di-backfill, satu slot `edit`, struk diabaikan, arsip tidak meninggalkan sesi, sesi yang sedang dibaca tampak kosong, id baris diberi nomor ulang, token tercetak lewat Debug sesi, aksesibilitas, tes dan gerbang yang lemah): semua diperbaiki kecuali yang dicatat di Sisa. **Sisa (ke prompt berikutnya / Fase 2b):** pengelompokan tanggal/proyek/workspace, urutan manual, filter, pencarian (server mendukung `query` pada cakupan stored), irisan cron/pesan, profile switcher; pin yang lebih tua dari halaman yang dibaca tidak tampil (daftar WS tidak mem-backfill pin seperti REST Electron); percakapan messaging tercampur di daftar; rename/arsip hanya untuk sesi yang terbuka (butuh revisi; Electron memakai REST untuk baris lain); preset model (reasoning effort, fast, service tier, daybreak) dan filter menu model; menu/dialog model masih panel di tempat, bukan overlay; `Command::Unwatch` untuk menutup sesi; timeline rail, hover time, reaksi, kartu file berubah dan grup respons Electron; spinner beranimasi. **Tidak dikerjakan dan alasannya:** screenshot berdampingan dengan Electron — mengambil jendela Electron pengguna yang sedang berjalan akan menampilkan percakapan pribadi mereka, dan menjalankan Electron dev memprovisikan lingkungan ke `~/.hermes` (lihat memori); perbandingan perilaku tertulis di bagian ini dari kode Electron. Golden belum di CI (Prompt 7); `f2-bridge` dijalankan manual (butuh instalasi Hermes yang bisa di-resolve; flaky sesekali pada start pertama home baru, lolos pada ulangan). |
| 2026-12-01 | Prompt 5: composer dan pengiriman | ✅ (review Fable ditunda ke akhir Fase 2a, atas permintaan pengguna) | **Kontrak Electron** (dipetakan dari `use-composer-submit`, `use-prompt-actions`, `canonical-protocol.ts`): `display.busy_input_mode` per sesi lewat `config.get {key:"busy"}` (bawaan desktop `interrupt`; mode belum dikenal **tidak** menjadi interrupt: kirim ditahan dan draf tetap, `-32601` → `queue`); `interrupt` = `session.redirect`, `steer` = `session.steer`, `queue` = `prompt.submit {queued:true}`; teks dengan lampiran atau saat ada prompt/permintaan menunggu jawaban selalu antre. Steer/redirect yang tidak terkirim (`data.reason` ∈ `execution_not_ready`/`stale_generation`/`unsupported_control`, atau `rejected` dengan `delivered:false`) dijadikan antrean; `rejected` lain mungkin sudah terkirim dan tidak pernah dikirim ulang. Semua kontrol (`session.interrupt`, `session.steer`, `session.redirect`, `prompt.resolve_unknown`) dipagari `execution_generation` yang dilacak model dari snapshot **dan setiap frame** (monoton), tidak pernah ditebak. **Model** `hermes-model::composer`: mode sibuk, `SendHow` (Enter / Cmd+Enter / Steer), `Interrupt`, `CancelQueued` (`prompt.cancel`), `SteerQueued` (`prompt.steer_queued`, hanya bila `controls` baris itu memuatnya), `ResolveUnknown`; completion (satu permintaan terbang, kueri terbaru berikutnya, jawaban basi dibuang, kegagalan = daftar kosong); lampiran: gambar lewat `image.attach_bytes` (PNG/JPEG/GIF/WebP ≤ 25 MiB, `path`+`mime` masuk `attachments`), file lewat `file.attach` (`ref_text` di depan prompt; path untuk gateway lokal, byte sebagai data URL ≤ 16 MiB untuk gateway lain), baca disk lewat `Command::ReadFile`/`Event::FileRead` (model tetap tanpa IO); kirim ulang input yang tak pernah masuk jurnal membawa lampirannya. 82 tes model (10 baru). **Bridge** membaca berkas di `spawn_blocking` dengan batas ukuran (cek ukuran lalu `take`). **UI** `hermes-ui::composer`: `TextEdit` per sesi (draf bertahan saat ganti sesi, disinkronkan dua arah dengan model; model yang mengembalikan kata-kata dari kirim yang ditolak mengisi ulang field), Enter/Shift+Enter/IME (dari Rune), Cmd+Enter antre, Esc hentikan, popover completion di caret (`/command` di awal draf, `@path` di mana pun; Up/Down/Tab/Enter/Esc; folder dimasuki tanpa spasi; popover jadi anak window karena posisi caret berkoordinat window), chip lampiran (tempel gambar, seret berkas; status membaca/mengunggah/gagal, hapus), tombol utama Send/Queue/Redirect/Steer/Stop menurut mode dan isi, tombol Steer terpisah, panel antrean (Cancel, Steer now bila ditawarkan, Discard untuk turn hilang), galat kontrol terlihat. 11 tes UI baru; 6 scene baru (composer, busy, slash, path, attachments, queue) dengan golden penuh dan sempit. **`f2-bridge` terisolasi** terhadap gateway sungguhan: busy mode terbaca (`interrupt`), kirim saat idle, redirect saat berjalan, antre lalu batal, steer, stop, completion slash (38 item) dan path, dua lampiran terunggah dan ikut di pesan; tidak ada perubahan di `~/.hermes`, job launchd, proses, atau direktori sementara. **Keputusan:** slash command yang dikirim dikirim sebagai teks prompt biasa (Electron menjalankannya lewat jalur lain; belum ada). **Sisa:** pemilih berkas native, tempel teks besar menjadi lampiran, riwayat ArrowUp, "Edit" baris antrean (`prompt.replace_queued`), `commands.catalog` dan cache completion, teks yang diketik menjawab clarify, urutan ulang antrean; `all_33_vectors` perlu Python dengan dependensi gateway (hanya jalan di CI, tidak di mesin ini). |
| 2026-12-01 | Prompt 6: approval, clarify, secret, sudo | ✅ (review Fable ditunda ke akhir Fase 2a) | **Kontrak Electron** (dipetakan dari `approval.tsx`, `clarify/`, `prompt-overlays.tsx`, `canonical-protocol.ts`, `server_requests.py`): canonical memakai event `approval.request`/`clarify.request` (+ `*.settled`, `request.cancel`) dan `approval.respond {choice}` / `clarify.respond {answer}` dipagari generasi; jawaban approval persis `{choice}` dan harus salah satu `choices` prompt itu (alasan penolakan hanya ada di wire lama, jadi tidak diminta); `sudo`, `secret`, `display.install.sudo` dijawab dengan hasil `{value}` di mana `""` = batal/tolak (pembatalan adalah jawaban, bukan kegagalan: diam tidak boleh terbaca sebagai izin). **Model** `hermes-model::prompts`: `Prompt::approval()` (pilihan hanya yang ditawarkan gateway, urutan kartu Run → sesi → selalu → tolak; kosong → Run/Reject; deskripsi kosong → "dangerous command"), `Prompt::clarify()` (pilihan kosong/spasi dibuang; multi-select hanya bila ada pilihan), `clarify_answer` (pilihan, teks "Other" yang menggantikan pilihan tunggal, beberapa pilihan = satu string JSON array berurutan seperti pilihan, kosong = dilewati; akhiran ` (Recommended)` hanya untuk tampilan), `Request::kind()`, `reply()`; `State::needs_you` dan `app_requests`; `session_id` kosong di `display.install.sudo` kini berarti tanpa sesi (sebelumnya terbaca sebagai sesi `""`). **UI** `hermes-ui::prompts`: satu kartu di depan di atas composer dengan "+N more waiting"; approval (perintah monospace dipotong 1.200 karakter, deskripsi, catatan batas waktu dari `timeout_s`, tombol hanya yang ditawarkan; "Always allow…" meminta konfirmasi dulu); clarify (radio/checkbox, "Recommended", "Other"/teks bebas, Send answer / Skip); sudo/secret/install dengan kolom `secure` Rune (tersamar, tanpa undo/salin, dibersihkan saat dibuang; Esc dan Cancel membalas kosong; nilai tidak pernah masuk state, `Debug`, atau log); sudo tanpa perintah memperingatkan seperti Electron; sesi yang menunggu jawaban ditandai titik kuning di daftar; kartu tidak mengambil fokus dari pesan yang sedang diketik (Enter di composer tidak pernah menyetujui perintah) dan, bila composer tidak fokus, tombol Run mengambil fokus. Teks status transcript "Answer it in the Hermes app for now" dihapus. 9 tes model baru (89), 6 tes UI baru (38), 8 scene baru, golden penuh dan sempit (49 gambar). **`f2-bridge --prompts` terisolasi** (mock LLM `script`, approvals `manual`): `[bahaya]` memunculkan kartu approval dengan perintah `rm -rf`, Reject menyelesaikan prompt dan turn berakhir; `[tanya]` memunculkan pertanyaan, pilihan terkirim dan turn berakhir; Stop saat approval menunggu membawa kartunya pergi; tidak ada sisa di `~/.hermes`, launchd, proses, atau direktori sementara. **Perbaikan CI Prompt 5:** `File::open` pada direktori gagal di Windows ("Access denied") sehingga pesan "is not a file" tidak muncul; metadata kini dicek sebelum membuka. **Keputusan:** batas waktu tampil sebagai catatan statis dari `timeout_s` (hanya event dengan `timeout_s`; Electron tidak menampilkan hitung mundur sama sekali) karena model tidak punya jam; jawaban multi-select dikirim sebagai string JSON array (cara `clarify.lock` menerimanya; payload canonical tidak mendokumentasikannya). **Sisa:** request server lama `approval`/`clarify` (wire non-canonical) belum punya kartu (autoritas sesi memakai event canonical); teks yang diketik di composer tidak menjawab clarify; `vault.*` dan folder/site approval; pintasan global Enter/Esc di kartu (Electron: hanya bila fokus tidak di kolom teks); kartu untuk sesi yang tidak terbuka tampil saat sesinya dibuka (sidebar menandainya); VoiceOver belum diperiksa (Prompt 7). |
| 2026-12-01 | Prompt 7: Settings, aksesibilitas, golden di CI | ✅ (review Fable ditunda ke akhir Fase 2a) | **"Buka Settings" — keputusan desain, karena Electron tidak punya aksinya** (dipetakan dari `apps/desktop/electron` dan `src`: Settings di Electron adalah layar native; satu-satunya hand-off ke browser adalah tautan alamat telanjang di Settings > Web Access; mekanisme tiket sekali pakai hanya ada di perintah Python `hermes webapp`, yang meminta tautan lewat control socket privat dan membukanya dengan cara yang menjaga tiketnya dari argv proses mana pun). Maka: **gateway lokal** → jalankan `hermes webapp` (stdout dibaca hanya untuk tahu apakah browser dibuka — bila gagal CLI mencetak tautan bertiket — dan tidak pernah ditampilkan atau dicatat; stderr tidak dibaca); **gateway remote/cloud lewat URL** → buka alamatnya tanpa kredensial (user, password, query, fragmen dibuang; hanya http/https), seperti tautan Web Access Electron, tanpa token/sesi/tiket di URL; **host SSH** → belum ditawarkan (Webapp-nya mendengarkan loopback host itu, dan yang diteruskan hanya port gateway) dan dikatakan di UI. `Command::OpenSettings` / `Event::SettingsOpened` (satu per waktu), `SettingsState` Idle/Opening/Failed, tombol Settings di kaki sidebar (nonaktif sebelum Ready dan selagi membuka) dengan status dan alasan gagal yang bisa ditutup. **Aksesibilitas D12:** satu daftar scene (`hermes_ui::scenes::SCENES`) kini dipakai `--scene`, golden, dan tes `every_control_of_every_scene_has_a_role_and_a_name` (pohon AccessKit setiap scene: semua yang bisa diklik atau difokus punya peran dan nama; >200 kontrol diperiksa). **Keyboard saja:** Rune menekan tombol terfokus dengan Enter hanya bila `press_on_return()` (selain itu Enter menekan tombol default jendela), jadi semua kontrol yang bisa ditekan kini memilikinya; `autofocus` Rune ternyata hanya untuk modal sehingga klaim "kartu mengambil fokus" dihapus; sebagai gantinya Tab di composer yang **kosong** pindah ke kartu yang menunggu (`prompt_focus_key`; hint di bawah composer menyebutnya) dan tidak pernah Enter yang menjawab, jadi pesan yang dikirim dengan Enter tidak bisa menyetujui perintah; kolom tersembunyi sudah punya fokus sejak requestnya menunggu. Tes: approval dan pertanyaan dijawab dengan keyboard saja (Tab, urutan tab, Enter), Tab tetap miliknya selama pesan sedang diketik. **Golden di CI:** langkah `cargo xtask golden` di job macOS (+ unggah gambar yang berbeda; `upload-artifact` v7.0.2 dipatok SHA, rilisnya > 7 minggu), cara memperbarui golden di `apps/desktop-rune/README.md`. 49 gambar (36 scene+ukuran sebelumnya + 13 baru dari Prompt 6; semua scene memuat tombol Settings). **Checklist VoiceOver manual (dijalankan sebelum rilis, belum dijalankan):** (1) jendela diumumkan "Hermes", sidebar sebagai navigasi; (2) pemilih koneksi membaca label dan statusnya; (3) baris sesi membaca "judul, running, needs your answer"; (4) transcript membaca pesan; pil tool diumumkan expanded/collapsed; (5) kolom "Message" dan tombol utama (Send/Queue/Redirect/Steer/Stop) berikut keadaan nonaktifnya; (6) popover completion sebagai listbox, pilihan terpilih diumumkan; (7) kartu "Approval needed" membaca perintah dan tombolnya, lalu "Answer sent"; (8) pertanyaan: radio/checkbox dan kolom Other; (9) kolom password diumumkan sebagai aman dan isinya tidak dibacakan; (10) banner `alert` diumumkan saat muncul; (11) tombol Settings dan status membuka/gagalnya. **Sisa:** pintasan global Enter/Esc di kartu seperti Electron (hanya bila fokus tidak di kolom teks; Rune `AppSpec::on_key` bisa memberinya); Settings untuk host SSH; golden menunggu runner macOS GitHub (antre/dibatalkan pada Prompt 2 dan 3). |
| 2026-12-01 | Prompt 8: build macOS dan cek update manual (D9) | ⏳ sebagian: belum ada Apple Developer ID, jadi tanda tangan dan notarisasi belum terbukti | **Keputusan D9 (dari pengguna):** nama **Hermes Rune**; feed = GitHub Releases repo fork ini (`Tantowiw/hermes-agent-rust-rune`, nama baru repo; klien tidak mengikuti redirect); **belum punya Apple Developer ID**. Bundle id belum diberikan pengguna: dipakai `io.github.tantowiw.hermes-rune` (bentuk baku untuk proyek di GitHub, diturunkan dari pemilik repo, tidak mengklaim domain siapa pun; satu konstanta `BUNDLE_ID` di `xtask/src/package.rs`, **ubah sebelum rilis bertanda tangan pertama bila ingin yang lain**). Tidak ada identitas, bundle id, atau feed Nous Research (ada tesnya). **Pengemasan** `cargo xtask package-macos`: build rilis → `Hermes Rune.app` (Info.plist dari templat, ikon `AppIcon.icns` hasil `packaging/make-icon.py` tanpa dependensi pihak ketiga, entitlements kosong karena hardened runtime tidak butuh apa pun: app tidak di-sandbox, tanpa JIT) → zip (`ditto`) dan dmg (`hdiutil`, dengan pintasan Applications), bernama versi + arsitektur. Tanda tangan dipilih lewat environment, bukan argumen: `APPLE_SIGNING_IDENTITY` → hardened runtime + timestamp + entitlements (dmg ikut ditandatangani); selain itu ad-hoc (jalan di Mac yang membangunnya, Gatekeeper menolaknya di Mac lain). `cargo xtask notarize-macos FILE...` memakai kunci API App Store Connect (file `.p8` + dua id dari environment; tidak ada password di command line) lalu staple. Workflow terpisah `desktop-rune-release.yml` (tag `desktop-rune-v<versi>` atau manual): memeriksa tag = versi Cargo, memutuskan dari ada/tidaknya enam secret apakah build bertanda tangan (nama secret ada di komentar workflow), mengimpor sertifikat ke keychain sementara, mengemas, notarisasi, memeriksa `stapler validate` dan `spctl`, mengunggah artefak, dan membuat rilis hanya bila bertanda tangan (atau prarilis bila dijalankan manual dengan `publish_unsigned`); tanpa secret ia memberi peringatan dan membangun ad-hoc. **Tidak terbukti** karena tidak ada kredensial: impor sertifikat, notarisasi, stapling, `spctl` yang menerima, dan jalur rilis (hanya YAML-nya yang diparse; `actionlint` tidak terpasang). Versi workspace dinaikkan ke 0.1.0. **Diverifikasi di Mac ini** (build rilis arm64, 42 MB; dmg 20 MB, zip 18 MB): dmg terpasang (mount), app di dalamnya lolos `codesign --verify --deep --strict`, `Signature=adhoc`, flag `runtime`, identifier benar, tidak ada path build di pustaka yang ditautkan; `spctl -a -vv` → **rejected** (sesuai harapan untuk ad-hoc); dijalankan dari bundle dengan `HOME` dan `HERMES_HOME` sementara: app mulai, menulis `logs/desktop.log` (versi 0.1.0, status Discovering lalu Failed "Hermes Agent is not installed" di home kosong), `~/.hermes` asli tidak tersentuh. Tidak dipasang ke /Applications (mengubah sistem di luar repo; menunggu izin). `--snap` hanya ada di build debug: binary rilis menjalankan app GUI. **Cek update manual:** tautan "Check for updates" di kaki sidebar; `GET /repos/<repo>/releases` lewat TLS trust store sistem, tanpa redirect, tanpa kredensial atau identitas pengguna (hanya `User-Agent: hermes-desktop-rune/<versi>`), badan dibatasi 4 MiB; hanya rilis publik (bukan draft/prarilis) bertag `desktop-rune-v<versi>` yang dihitung karena repo ini juga membawa rilis Hermes upstream; versi dibandingkan angka demi angka; halaman unduhan hanya dibuka bila `https://github.com/<repo>/releases…` (tanpa userinfo; diperiksa lagi di bridge apa pun yang diminta model). Tidak ada auto-update. 3 tes unit + 2 integrasi (feed lokal: terbaru, sama, 403, 404, bukan JSON, redirect tidak diikuti, tidak terjangkau, isi request), 1 tes model, 1 tes UI, scene `update-available`. **Sisa:** semua yang butuh Apple Developer ID (di atas); Windows/Linux (Fase 7); build universal (hanya arm64 sekarang). |
| 2026-12-01 | Review Fable 5.2 high atas Prompt 5–7 (satu review di akhir, atas permintaan pengguna) dan perbaikannya | ✅ 4 MAJOR + 8 MINOR diperbaiki; 2 MINOR dicatat | Review membangun probe dan mutan di worktree terpisah; 4 MAJOR dikonfirmasi dengan menjalankan kode. **MAJOR 1 — kolom sudo/secret mengambil dan mengembalikan fokus sendiri:** ekor password yang sedang diketik bisa jatuh ke composer lalu terkirim sebagai `session.redirect`; pesan yang sedang diketik bisa terkirim sebagai password; ketikan berpindah ke request lain. Kini kolom dibuat tanpa fokus; `App::tick` memberinya fokus hanya setelah kartunya tenang dan bila tak ada kolom pesan yang fokus (kolom pesan dilepas fokusnya lebih dulu); kolom per request punya kunci sendiri (`secret-input-<id>`); bila kolom yang sedang fokus hilang (batas waktu, dijawab di tempat lain) fokus dilepas (`Tx::blur` lewat `App::drive`), karena Rune sendiri memindahkannya ke composer — dibuktikan sebelum perbaikan (`composer focused true`, sisa ketikan masuk draf) dan tes kini gagal tanpa perbaikan. Tab di composer kosong juga menuju kolom itu. **MAJOR 2 — klik ganda pada "Run" menyetujui perintah berikutnya tanpa terlihat** (kartu berikutnya menggantikan yang dijawab dengan tombol yang sama di titik yang sama): kartu yang baru muncul mengabaikan tekanan selama 0,6 detik (`SETTLE_S`; tombol dinonaktifkan, dan penjaga ada di `answer_*`/`pick`/`submit_secret` sehingga jalur keyboard ikut terjaga); kartu depan dicatat saat `dispatch` juga supaya tidak ada celah satu frame; `tx.wake_at` membangunkan app tepat saat tenang. Sebelum jam berjalan (scene, snapshot) tidak ada yang ditunggu. **MAJOR 3 — perintah yang disetujui terpotong di 1.200 karakter:** kini seluruh teks, di blok setinggi maksimal 180 pt yang bisa digulir (tes: ekor 6.000 karakter ada di pohon aksesibilitas). **MAJOR 4 — fallback steer/redirect menghilangkan pesan:** redirect yang tidak terkirim menghapus draf baru dan lampiran yang diketik sesudahnya; kegagalan biasa membuang teks pertama bila draf terisi; ganti koneksi di tengah jalan membuang teksnya. Kini fallback memasukkan pesannya sendiri ke antrean tanpa menyentuh draf/lampiran (`enqueue(.., take_composer: false)`); kegagalan mengembalikan kata-kata ke draf bila kosong, bila tidak menjadi baris `NotSent` yang bisa dikirim ulang atau dibuang; kata-kata steer yang masih menunggu jawaban dikembalikan ke draf saat koneksi diganti. **MINOR:** Esc tidak menghentikan turn yang menunggu jawaban (seperti Electron); Enter di kolom "Other" kosong tidak lagi melewati pertanyaan; kata-kata steer tidak lagi tercetak lewat `Debug` (`Words`); kirim yang tak pernah masuk jurnal mengembalikan gambarnya bersama teksnya; item completion tidak terbawa ke jenis token lain (`/model ` → `@sr`); mode busy dinormalkan seperti Electron (kata tak dikenal = `interrupt`) dan dibaca ulang saat gateway kembali Ready; tombol utama berkata "Queue" dan Steer tidak ditawarkan selagi ada yang menunggu; `approval`/`clarify` dikeluarkan dari `DESKTOP_SERVER_REQUESTS` (tanpa kartu, gateway kini menolaknya segera, bukan menggantung); alasan yang diberikan `hermes webapp` saat gagal ditampilkan kecuali bisa memuat tautan atau tiket; clutter dan komentar dokumentasi yang salah tempat dirapikan. **Tes:** model 100 (9 baru; mutan yang selamat — Stop tanpa `running`, generasi tak monoton, pembersihan `SessionGone`, penjaga `Reading`, cabang `(_, None)`, penjaga draf di jalur galat — masing-masing punya tes), UI 52 (8 baru: klik ganda dengan dua approval menunggu, kolom tersembunyi vs pesan, kartu sesi lain tak tampil, peran/nama tombol, Send answer/Steer dinonaktifkan sesuai keadaan); mutasi tidak dijalankan ulang. `f2-bridge` dan `f2-bridge --prompts` lolos lagi terhadap gateway sungguhan, tanpa sisa. **Dicatat, tidak diperbaiki:** (13) approval berjenis edit belum menampilkan diff (`payload.edit`); (14) `read_capped` memeriksa metadata lalu membuka, jadi berkas yang diganti FIFO di antaranya memblokir thread — menutupnya butuh membuka non-blocking (`O_NONBLOCK`), yang di workspace `unsafe_code = "forbid"` berarti dependensi `libc`; jalurnya adalah berkas yang dipilih pengguna sendiri. **Ditangkap CI setelah itu (dan diperbaiki):** langkah golden di runner macOS GitHub berjalan dan 48 dari 50 gambar identik byte demi byte dengan yang dibuat di Mac pengembang (golden terbukti stabil lintas Mac) tetapi `clarify-multi` berbeda 7 byte: glyph `☑`/`☐`/`◉`/`○` jatuh ke font cadangan sistem yang berbeda, jadi tanda pilihan kini digambar sebagai bentuk; `xtask` tidak bisa dikompilasi di Windows karena `std::os::unix::fs::symlink` di `package.rs`, diganti `ln -s` yang hanya dijalankan di macOS. Pelajaran: teks atau glyph apa pun yang bergantung pada font cadangan sistem tidak boleh masuk golden. |
| 2026-12-01 | Prompt 9: pemeriksaan penutup Fase 2a | ⏳ **belum bisa ditutup**: dua syarat menunggu pengguna | CI hijau di kelima job pada commit `955e8b5185` (macOS, Linux, Windows, inti portabel, kompatibilitas store dengan Electron), termasuk langkah golden di runner macOS GitHub. **Per syarat "Selesai jika":** (1) *dipakai setiap hari untuk chat dengan Hermes di VPS tanpa Electron* — **menunggu pengguna**; daftar cek dan format catatan di `FASE2A-DOGFOODING.md`; belum dijalankan. (2) *koneksi putus pulih sendiri tanpa kehilangan pesan* — terbukti **otomatis dan terisolasi**: `f1-gateway` (seq tepat sekali setelah socket diputus), `f1-journal` (crash di tengah kirim: tidak hilang, tidak ganda), `f2-bridge` (gateway di-`kill -9`: pulih sendiri, sesi terdaftar ulang), tes model (prompt yang dikirim ulang satu kartu dan tetap "answered", steer yang menunggu saat koneksi ganti kembali ke draf), jam sadar-tidur di driver; **uji nyata lewat SSH ke VPS dijalankan 2026-12-01 dengan izin pengguna** (hanya di `~/hermes-rune-test-<pid>` lewat `remote_isolation`, kunci SSH yang ada, tanpa password): `f1-gateway --ssh` — start pertama di host 119,6 s, Ready 4,6 s, putus socket di tengah aliran lalu pulih sendiri 1.985 ms, seq 1..=421 tepat sekali, 66 delta di-replay dan 126 live setelah resume, tanpa celah; `f1-journal --ssh` — klien dimatikan sebelum kirim dan sesudah kirim: jurnal menyimpannya, setelah dicoba ulang transkrip tepat satu (antre/terminal), jurnal kosong, tidak ada pesan hilang atau ganda. Potret baca-saja VPS sebelum dan sesudah (empat unit `hermes*` produksi dengan pid-nya, hash `config.yaml` dan `.env`, daftar profil, folder uji) **identik**; tidak ada unit, proses, atau folder sisa di VPS maupun soket di Mac. **belum**: tidur laptop sungguhan (hanya disimulasikan lewat jam) dan kirim-saat-terputus lewat SSH dari app Rune sendiri (uji ini memakai klien spike, bukan UI). (3) *golden ±20 scene lolos di CI* — **terpenuhi**: 50 gambar (scene dan ukuran lebar/sempit), 48 identik byte demi byte antara Mac pengembang dan runner GitHub pada percobaan pertama, 2 beda karena glyph font cadangan lalu diperbaiki; hijau pada `955e8b5185`. (4) *build macOS terpasang dari dmg* — **sebagian**: dmg dan app terbentuk dan terverifikasi (`codesign` valid, ad-hoc), tetapi tanpa Apple Developer ID `spctl` menolaknya, notarisasi/stapling belum pernah jalan, dan tidak dipasang ke /Applications. **Fase 2b belum disusun** (FASE2B-PROMPTS.md): Prompt 9 mensyaratkan semua syarat hijau lebih dulu. **Yang dibutuhkan dari pengguna untuk menutup Fase 2a:** (a) beberapa hari dogfooding dan catatannya; (b) Apple Developer ID sebagai secrets repo (enam nama di komentar `desktop-rune-release.yml`) lalu satu run rilis; (c) izin untuk uji SSH ke VPS; (d) bila ingin bundle id selain `io.github.tantowiw.hermes-rune`, sebutkan sebelum rilis bertanda tangan pertama. |

### Log kemajuan Fase 2b

Prompt per bagian: `FASE2B-PROMPTS.md` (13 prompt, satu per sesi). Buku paritas: `PARITY.md` (dibuat oleh `cargo xtask parity-ledger`; keputusan per area di `contract/parity-map.txt`).

**Referensi beku Fase 2b: `main` `64a0dbbc`** (2026-12-01; checkout kerja `desktop-rune/plan` berada di atasnya; `hermes --version` dari checkout: "upstream 64a0dbbc · local 7cd41ed8 (+37 carried commits)"). Perilaku Electron/React/Python dibaca dari commit itu; sinkron upstream hanya di batas fase (§7).

| Area Fase 2b | Sumber perilaku (di commit referensi) |
|---|---|
| Koneksi (Prompt 3) | `apps/desktop/src/app/settings/connections-registry.tsx`, `app/gateway/`, `src/store/connections.ts`, `src/components/remote-setup/`, `electron/gateway-connections-store.ts`; REST uji jangkauan `hermes_cli/web_routers/gateway_connections_reach.py` |
| Config, env, tampilan (4) | `app/settings/config-*.tsx`, `env-credentials.tsx`, `credential-key-ui.tsx`, `appearance-*`, `src/api/config.ts`, `src/lib/ui-preferences`; `hermes_cli/web_routers/config_env.py` |
| Model, provider, profil (5) | `app/settings/model-*`, `providers`, `custom-endpoints-settings.tsx`, `fallback-models-field.tsx`, `aux-task-rows.tsx`, `app/shell/model-*`, `app/profiles/`, `src/api/models.ts`, `profiles.ts`; `web_routers/models.py`, `oauth.py`, `profiles.py`, `delegation.py` |
| Capabilities, vault (6) | `app/capabilities/*` (skills, toolsets, mcp), `app/settings/vault*`, `src/api/skills.ts`, `toolsets.ts`, `mcp.ts`; `web_routers/skills.py`, `tools.py`, `mcp.py` |
| Onboarding (7) | `src/i18n/en_onboarding.ts`, `app/settings/onboarding*`, `components/remote-setup/first-run.tsx`, `local-setup-offer.ts`, `store/setup-beat.ts` |
| Operasi sesi (8) | `src/api/canonical-protocol.ts` (+ `canonical-rewind-*.test.ts`), `app/session/`, `app/chat/session-tile-*`, `app/context-menu/` |
| Composer, slash (9) | `app/chat/composer/`, `src/lib/desktop-slash-commands.ts`, `desktop-slash-registry.json`, `app/session/hooks/use-prompt-actions/`, `large-paste.ts` |
| Subagent, usage (10) | `src/store/subagents.ts`, `app/chat/right-rail`, `app/shell/context-usage-panel.tsx`, `statusbar-*` |
| Projects, sidebar (11) | `app/chat/sidebar/`, i18n projects, `src/store/` projects; `web_routers/sessions.py` |
| Window, palette, pintasan (12) | `app/command-palette/`, `app/session-switcher.tsx`, `app/settings/keybind-settings.tsx`, `electron/*` (windows) |

| Tanggal | Langkah | Status | Catatan |
|---|---|---|---|
| 2026-12-01 | Prompt 1: pembukaan Fase 2b | ✅ (lihat "Sisa" dan "tidak terbukti" di bawah) | **Dogfooding 2a:** belum ada catatan. Tabel di `FASE2A-DOGFOODING.md` masih kosong, dan `desktop.log` (dibaca saja, tidak diubah) tidak memuat satu baris pun bertag `[rune]`: isinya log app Electron (`[hermes]`), baris terakhir 30 Nov 23:18. Jadi tidak ada temuan yang menghalangi dan tidak ada yang diperbaiki; Fase 2b berjalan sambil menunggu dogfooding dan Apple Developer ID. **REST sampai ke app:** `Command::Rest { tag: RestTag, request: RestRequest }` dan `Event::RestAnswered { tag, result: Result<Sensitive<Value>, RestFailure> }`; halaman meminta lewat `Event::AskRest { slot, request }`. `hermes-model::rest`: satu **slot** per data yang diminta (`config`, `config:work`); ask terbaru slot itu yang menang (counter generasi), jawaban untuk ask lama atau koneksi yang sudah ditinggalkan (epoch) tidak mengubah apa pun; nilai terakhir yang baik dipertahankan saat dibaca ulang atau gagal (merge, tidak clobber), galat dihapus oleh ask berikutnya; tulis memakai slot sendiri per niat. `RestFailure { kind, status, message }` dengan `is_unserved()` (404/405 **bawaan FastAPI** `{"detail":"Not Found"}`/`"Method Not Allowed"` atau halaman HTML: fitur disembunyikan dengan penjelasan, plan §2.2.9; 404 dari handler seperti "Session not found" bukan itu), `is_refused()` (401/403), `needs_sign_in()`, `is_conflict()` (409/412). JSON `Sensitive`; `Debug` event/state/slot hanya bentuk, pesan galat hanya panjang (422 FastAPI memantulkan nilai yang dikirim), query pada path hanya panjang; `Event::ForgetRest { slot }` membuang nilai (kredensial yang di-reveal tidak boleh hidup lebih lama dari halamannya). Bridge meneruskan ke `Gateway::request` (aturan Electron sudah di inti dan teruji di `rest/tests.rs` dan `remote/tests.rs`: tiket `native-http` baru per percobaan lokal/SSH, token `X-Hermes-Session-Token` + header tambahan pada remote, bearer OAuth yang ditolak gerbang diputar sekali dan GET diulang, retry 200/400 ms hanya bila terbukti belum sampai, timeout 30 s per percobaan dan tidak pernah diulang, redirect tidak diikuti, HTML = rute tidak ada). **Tambahan bridge:** request yang ditanyakan di epoch lain dari koneksi sekarang ditolak tanpa dikirim (tulis untuk gateway yang sudah ditinggalkan tidak boleh sampai ke gateway yang baru); tanpa koneksi, model tetap mendengar jawaban (`NotConnected`). **Tes:** 9 tes kontrak model (ask terbaru menang kedua arah, slot saling bebas, galat menjaga nilai, epoch, jawaban tanpa ask, pemetaan `RestError`, tidak ada nilai/pesan server/query di `Debug`, forget); 7 tes bridge terhadap server HTTP lokal palsu (200 + kredensial/header/tidak ada Origin/tidak ada tiket pada token mode + badan tulis; 401/403/404/500/HTML/redirect dengan pesan server dan **tepat satu kali kirim**; timeout 300 ms tidak diulang; epoch lain dan tanpa koneksi; dua panggilan sekaligus dijawab terbalik, masing-masing ke tag-nya; path yang tak bisa dikirim dijawab seketika; koneksi dibangun ulang di epoch yang sama menjawab semua yang masih terutang). Tiket yang tidak pernah dipakai dua kali di tingkat bridge **tidak** diuji dengan server palsu (gateway lokal butuh kanal tiket); buktinya: aturan inti (`every_retry_mints_a_new_ticket_and_no_ticket_is_sent_twice`) dan `f2-bridge` terhadap gateway sungguhan, tempat enam GET sekaligus (`/api/status`, `/api/config` ×2 dengan dan tanpa `?profile=default`, `/api/profiles`) semuanya 200 (tiket yang dipakai dua kali = 401) dan rute yang tidak ada dijawab 404 = "unserved"; hasil `f2-bridge` lulus penuh dan `~/.hermes`, launchd, proses dan direktori sementara tidak berubah/tersisa. **Buku paritas:** `cargo xtask parity-ledger [--check]` memindai `apps/desktop/src/app` (satu unit per direktori/berkas sumber dengan jumlah berkasnya, sehingga pertumbuhan membuat ledger basi; `settings`, `capabilities`, `chat`, `shell`, `right-sidebar` dipecah satu tingkat), plugin bawaan app `apps/desktop/src/plugins` (D2: hermes-bots dipecah, kanban, radio) dan plugin server `plugins/*` (sebagai jenis terpisah), keluarga method OpenRPC (katalog legacy dan kanonik digabung, dengan berapa yang bertipe), keluarga event (`x-notifications`), server request, dan router REST (berkas atau paket, semua variabel router, `api_route`/`websocket`/`head`, dengan jumlah rute); `contract/parity-map.txt` menyimpan keputusan tiap area (status: `done`, `phase <fase> [P<n>]`, `out`, `unscheduled`, `server`); area baru tanpa baris, atau baris yang areanya hilang, menggagalkan `--check` (yang menjalankan perbandingan byte dengan `PARITY.md`). Dipasang di CI: langkah di workflow utama (Linux) dan workflow `desktop-rune-ledger.yml` yang murah, dipicu oleh sumber upstream (`apps/desktop/src/app/**`, `plugins`, `web_routers`, katalog OpenRPC). Hasil: 160 area app, 38 plugin bawaan, 17 plugin server, 72 keluarga method, 44 keluarga event, 16 server request, 39 router; `--check` diuji pada pohon sementara (area baru, baris basi, katalog baru, area yang tumbuh, ledger basi, deterministik); setiap prompt 2–12 punya area di tabel "Fase 2b per prompt" (prompt 1 dan 13 tanpa area: pembukaan dan penutupan). **Pemetaan awal dibuat agen, bukan pemilik fork: tinjau `contract/parity-map.txt`.** **Allowlist + fixture:** 59 method (keluarga `onboarding`, `setup`, `profiles.*`, `vault`, `skills`, `toolsets`, `tools`, `mcp`, `projects`, `project.facts`, `subagent`, `usage.bars`, `insights.get`, `session.context_breakdown`, `session.account_usage`), 10 event (`subagent.*`, `projects.changed`, `skills.changed`, `onboarding.ended`, `setup.ready`) dan 4 server request (`setup_beat`, `vault.unlock_prompt/save_login/code`) bertipe; `gen-contract` dijalankan. **Temuan yang mengubah rencana:** `session.branch`, `.branch_whole`, `.compress`, `.cwd.set` dan `.workspace.move` dijawab `-32601` oleh session authority (direkam, termasuk di Hermes v0.23.4): di sana branch, compress, rewind dan workspace adalah operasi **`session.mutate`** (`operation: branch / compress / rewind / workspace`, `expected_revision`, `expected_generation`, `request_id`; Electron menulis ulang nama lama menjadi mutasi di `canonical-protocol.ts`), jadi nama lama sengaja **tidak** di allowlist dan **Prompt 8 memakai `session.mutate`**. Keempat operasi direkam sukses (branch, compress, workspace, rewind ke `row_id` pesan pertama). Rekaman baru: `recorded-2b.json` (200 frame) dan `recorded-rest.json` (15 jawaban HTTP: status, config, defaults, **schema** [bahan Prompt 4], env [nilai tersensor], model, provider OAuth, endpoint kustom, delegasi, skills, toolsets, MCP, profil) lewat `cargo xtask record-fixtures --part 2b --hermes <launcher checkout>`; diisolasi (HERMES_HOME/HOME sementara, env bersih, LLM tiruan); tidak ada path sementara, nama pengguna, atau kunci di berkas. Tes `recorded_2b.rs`: setiap permintaan dan jawaban method 2b yang direkam diparse dan tidak kehilangan satu key pun; **setiap method 2b tercatat: dijawab, atau disebut di `NOT_RECORDED` beserta alasannya** (13: `onboarding.start/skip/set_run`, `vault.add/remove/unlock/source.set/preview.fill`, `mcp.servers.set_api_key`, `mcp.servers.oauth.*` ×4; `tools.configure` direkam tanpa `session_id`: dengan id sesi authority, handler lama menjawab `session not found`) sehingga entri allowlist baru tanpa rekaman menggagalkan tes; 5 nama lama dipaksa tetap `-32601`; lima koleksi (`projects.list/tree`, `mcp.catalog`, `mcp.servers.list`, `toolsets.list`) punya baris; setiap nama allowlist 2b (method, event, server request) harus ada di tabel tes, direkam, atau disebut tak-terekam dengan alasan (entri allowlist baru tanpa rekaman menggagalkan tes; terbukti dengan mutasi); `projects.changed` dan `skills.changed` (muncul di rekaman) diparse; tipe nilai ikut dicek, bukan hanya key; tak ada kredensial di rekaman; satu baris rusak disisihkan, bukan seluruh daftar, untuk empat koleksi baru; bentuk jawaban HTTP (skema punya tipe string/boolean/select, env hanya nilai tersensor). **Kebijakan field wajib (diputuskan):** wajib berarti wajib (parse bertipe gagal bila key wajib hilang, seperti schema); jawaban tetap JSON mentah sampai itu (halaman menampilkan "jawaban tak terduga" dengan teks gateway, bukan layar kosong); koleksi yang ditampilkan dibaca baris demi baris lewat `hermes_wire::rows` (sudah dipakai `sessions.rs` untuk `session.list`; kini terbukti pada empat koleksi 2b), baris rusak dicatat untuk log; hasil tetap model tertutup, payload event terbuka. **Tidak terbukti:** event `subagent.*`, `onboarding.ended`, `setup.ready` dan server request `setup_beat`/`vault.*` bertipe dari katalog tetapi tidak ada alur terekam yang menghasilkannya (butuh delegasi, onboarding, kartu vault); jalur hidupnya dibuktikan prompt yang merendernya. Banyak jawaban terekam hanya berbentuk kosong (`vault.list` tanpa item, `usage.bars` `available:false`, `subagent.list/roster` kosong, `project.facts` null, `projects.discover_repos` kosong; kompres menjawab `noop`, bukan pemadatan nyata): tipe baris yang dirender Prompt 6, 10, 11 belum punya contoh nyata dan dilengkapi di prompt itu. Pemetaan status di ledger itu penilaian, bukan bukti. OAuth bridge (bearer) diuji di inti, bukan di bridge dengan server OAuth palsu. |
| 2026-12-01 | Review Fable 5.2 high atas Prompt 1 dan perbaikannya | ✅ 8 MAJOR + 15 MINOR: semua ditangani kecuali yang dicatat | Review membangun mutan di worktree terpisah; tidak ada BLOCKER, model/bridge REST bertahan terhadap mutasi (epoch, generasi, Debug). **Diperbaiki:** (M1) ledger memindai plugin yang salah: kini plugin bawaan app (`apps/desktop/src/plugins`) dan plugin server sebagai jenis terpisah; (M2) katalog kanonik dan notifikasi tak terlihat: digabung, dan keluarga event menjadi jenis `event`; (M3) hitungan rute salah untuk 13 router: semua variabel router, `api_route`/`websocket`/`head`, paket; (M4) tidak ada tes untuk `--check`: satu tes pohon sementara (area baru ×4 jenis, katalog baru ×3, baris basi, area tumbuh, ledger basi, deterministik); (M5) status peta salah: `request approval/clarify` `out`, `setup_beat`/`vault.*` ke P7/P6, `shell/hooks`, `hooks`, `chat/close`, `shell/approval`, `shell/butterbar`, `update-error-report`, `settings/shared`, `settings/test` (helper tes dilewati), `method config/prompt`, `rest status`; (M6) tes rekaman kini membandingkan tabelnya dengan allowlist (mutan: entri allowlist baru tanpa rekaman kini merah) dan event/server request dihitung; (M7) tes bridge untuk dua panggilan terbalik dan jawaban seketika (kedua mutan merah); (M8) tipe hasil generate mencetak password, rahasia vault, kunci API lewat `Debug`: generator kini menulis `Debug` yang menyensor kolom `password`/`secret`/`token`/`api_key`/`bearer_token` dan `value` pada panggilan kunci/rahasia (tes). Minor: path dan query di `Debug` (query hanya panjang), `ForgetRest`, `is_unserved` hanya untuk 404/405 bawaan router, koneksi dibangun ulang di epoch yang sama menjawab yang terutang (tes), jeda sebelum klaim "tidak pernah dikirim", ledger melewati `__pycache__`/`.spec.`/`__tests__`/berkas uji dan menolak argumen yang tak dikenal (`record-fixtures` juga), BOM di peta, event 2b yang terekam diparse, `tools.configure` direkam tanpa `session_id`, tipe nilai dicek di `lost_keys`, pemindaian kredensial di rekaman, rekaman tak lagi memuat disk/pid/install id/port mock host perekam, tabel "Sisa" dilengkapi, "Baca dulu" Prompt 2–13 menyebut log 2b, Prompt 3/8/11/13 menerima butir yang tadinya tak punya rumah. **Dicatat, tidak diubah:** ledger hanya mencatat jumlah berkas, bukan baris, sehingga kode yang tumbuh di dalam berkas tak terlihat; kompres hanya terekam `noop`; `record-fixtures` sekali meninggalkan home sementara (`hermes-record-<pid>`, balapan saat pembersihan; dihapus, tidak ada yang lain tersisa); `f2-bridge` menangkap satu akibat perbaikan: gateway nyata menjawab rute `/api` yang tak dikenal dengan `No such API endpoint` (bukan `Not Found` FastAPI), yang kini juga dihitung sebagai "unserved". |
| 2026-12-01 | Prompt 2: kerangka i18n (en) dan uji IME CJK | ✅ (review menyusul di sesi ini; IME asli dan bahasa selain en belum) | **Pemeriksaan `rune-i18n`** (rev Rune yang dipatok, tanpa rev baru): katalog JSON datar per area dan locale dihasilkan saat build (`codegen`), kunci dicek saat kompilasi (`Key::named` dalam `const`), `{{nama}}`, plural CLDR, angka/daftar ICU4X, `system_languages` + `negotiate`. **Portabel:** crate baru `hermes-text` lolos `check-portable --strict` (wasm32, iOS, Android) dan tidak membawa runtime. **Ukuran** (build rilis `hermes-desktop`, macOS arm64): 44.117.232 → 44.415.088 byte (+297.856, +0,68%), data CLDR dan katalog `en` termasuk (dikoreksi oleh review: angka 44.414.624 yang tertulis semula tidak cocok dengan build commit ini). **Rancangan:** `crates/hermes-text` memegang katalog (`i18n/<area>/en.json`, lapisan per area: connection, sidebar, chat, composer, prompts, transcript, model, status, notes), makro `key!`/`plural!`/`msg!`/`count!` (`count!` dihapus di perbaikan review: tidak dipakai produksi dan contoh doc-nya salah), dan dua tipe: `Msg` (kunci + nilai, `Debug` hanya nama dan panjang) dan `Text` (`Raw` untuk teks yang bukan kita: galat gateway, galat OS; atau `Msg`). **Penerjemah adalah nilai, bukan global:** `App.i18n` (`I18n` per app) sehingga dua window atau dua tes berbicara dua bahasa sekaligus; `App::set_locale`/`prefer_languages` (urutan: pilihan tersimpan di `ui-preferences.json` kunci `hermes.desktop.rune.locale.v1` yang tidak dipakai Electron (dikoreksi: Electron menyimpan bahasanya di `display.language` pada `config.yaml` profil, bukan di store sendiri seperti tertulis di doc; Rune belum membacanya), lalu bahasa sistem, lalu `en`; locale `pseudo` tidak pernah dipilih negosiasi), `App::say(&Text)`; makro `t!`/`tf!`/`tn!` di hermes-ui. **Dipindahkan:** semua literal tampilan hermes-ui (±250: connection, sidebar, chat, composer, prompts, transcript, model_menu, status, pembungkus pesan galat) dan kalimat buatan model/bridge menjadi `Msg` yang dirender view: `EditState::{Failed,Deferred}`, `ModelCatalog.error`, `AttachState::Failed`, catatan steer/redirect, `AssistantState::Failed`, `Entry::Notice`, `OpenSession::{read_error,control_error}`, `SessionList.error`, `Connection.unusable`, `UpdateState/SettingsState::Failed`, hasil `FileRead`/`SettingsOpened`/`DownloadOpened`/`UpdateChecked`, kegagalan panggilan dari bridge (`Failure::said(msg, english)`: `Failure.local`), teks pembuka (`Port::open_electron` kini `Result<(), Text>`; "tidak ada Hermes home" dan "thread koneksi gagal" lewat katalog). Angka dan jumlah lewat i18n (`{{n}}` berformat, plural untuk sesi, pesan, antrean, karakter yang dipotong; dikoreksi: saat itu hanya lima plural itu, angka lain seperti `+N more waiting`, menit/detik, percobaan ke-N, batas waktu dan MB masih mentah, lihat baris review). **Sengaja tetap apa adanya** (label "diagnostik platform" ini salah untuk banyak butirnya: banyak yang kalimat buatan kita di driver; daftar lengkap dan label yang benar di baris "Review Fable Prompt 2 + perbaikan"; ditampilkan di dalam kalimat yang diterjemahkan): alasan `Status::{Failed, WaitingForUpdate, SignInRequired, Reconnecting}` dari gateway/driver/SSH, alasan jurnal (`Sending::{Refused, Uncertain, NotSent}`), galat `update_check`/`webapp`/`browser` (campuran kalimat tetap dan galat OS), `RestFailure.message` (belum ada tampilannya), teks galat server; semuanya `Text::Raw` atau String yang dibungkus, dicatat di sini agar dipindah ke kunci saat halamannya dibangun. **Penjaga:** `cargo xtask check-strings` (di CI Linux) gagal bila literal yang terbaca seperti teks (ada spasi atau huruf kapital, dan ada huruf/angka) muncul di view (lubangnya dicatat dan ditambal di baris review) (`crates/hermes-ui/src`, kabel `apps/hermes-desktop/src`; bukan tes/scene fixture, bukan setelah `#[cfg(test)]`, bukan `expect`/`panic`/`assert`/`tracing`/`env!`); pengecualian bertanda `// i18n-ok: alasan` (ada 5: ikon+nama berkas, tanda+label, dua `eprintln` stderr, nama produk). Tes: leksikal (komentar, string mentah, lanjutan baris, `//` di dalam string, char/lifetime), pohon repositori ini bersih. **Golden tidak berubah** (50 scene cocok) dan semua tes UI lama lulus tanpa perubahan teks: katalog `en` memuat kalimat yang sama. **Locale pseudo** (fitur `pseudo`, hanya dev-dependency hermes-ui; dihasilkan `build.rs` dari `en`: aksen, +40% teks, dibungkus `[ ]`, `{{nilai}}` utuh): 33 scene × 2 ukuran (960×640 dan 390×700) dirender dalam `en` dan `pseudo`, dan teks yang tidak muat hanya dihitung bila baru muncul di pseudo; **hasil yang diklaim: nol temuan baru. Klaim ini salah**: pendeteksinya hanya membandingkan teks dengan kotaknya sendiri, sehingga label di dalam `row()`/`.center()` yang lebih lebar dari induknya tidak terlihat; review menemukan luapan nyata yang hanya muncul di pseudo (lihat baris review). Pendeteksinya diuji sendiri pada elemen sintetis (teks tanpa wrap/truncate yang tak muat terdeteksi; wrap dan `truncate()` disengaja dibiarkan) dan memeriksa lebar/tinggi kotak, klip samping oleh leluhur, dan keluar jendela (dikoreksi: hanya pemeriksaan lebar yang benar-benar teruji sendiri). Batas: baris yang berada di luar viewport daftar virtual tidak dinilai, dan alasan platform yang tetap Inggris tidak diperpanjang. **IME CJK headless** (`crates/hermes-ui/src/tests.rs`): Jepang (に→にほ→にほん, commit 日本), Mandarin pinyin (n→ni→ni h→ni hao, commit 你好) dan Korea (ㅎ→하→한→한ㄱ, commit 한; dikoreksi: urutan ini tidak setia pada IME 2-Set, yang mengomit 한 lalu membuka preedit ㄱ baru) di kolom pesan, kolom "Other" pertanyaan, dan kolom ganti judul: preedit tidak masuk teks, Enter dan Esc saat komposisi tidak mengirim/menjawab/menyimpan/menghentikan turn (Rune menyerahkannya ke input method), commit masuk, dan setelahnya Enter mengirim persis teks itu dan Esc menghentikan turn (jadi tesnya tidak kosong; dikoreksi: separuh kosong, karena kolom pesan kosong sehingga Enter memang tidak mengirim apa pun, dan Esc di kolom judul tidak berefek sama sekali); campuran tiga bahasa dalam satu draf terkirim utuh. **Tidak terbukti:** IME asli di macOS (jendela kandidat, ganti sumber input di tengah komposisi, Retina/monitor luar), bahasa selain `en` (belum ada katalog terjemahan), tampilan sandi dengan IME. **Daftar cek manual IME asli (untuk dijalankan sebelum rilis, macOS):** (1) Jepang (Hiragana): ketik "nihon" di kolom pesan, garis bawah preedit di caret, jendela kandidat muncul di caret (bukan di sudut jendela, juga bila draf panjang atau jendela di monitor lain); Spasi mengonversi; Enter pertama memilih/komit dan tidak mengirim, Enter kedua mengirim. (2) Pinyin (Sederhana): "nihao", angka 1–9 memilih kandidat dan tidak mengetik angka; Esc membatalkan komposisi tanpa menghentikan turn yang berjalan. (3) Korea (2-Set): "hangeul", suku kata terbentuk di bawah caret, Backspace menghapus per jamo, Spasi/Enter komit. (4) Ganti sumber input (Ctrl+Space) di tengah komposisi: tidak ada teks rusak atau ganda, preedit tidak tertinggal. (5) Hal yang sama di kolom "Other" pertanyaan dan kolom ganti judul. (6) Papan emoji (Ctrl+⌘+Space) dan dikte menyisipkan di caret. (7) Kolom sandi/rahasia: komposisi tidak tampil dan tidak tersimpan dalam teks polos. (8) Draf 10.000 karakter: mengetik dengan IME tetap lancar. (9) Layar Retina dan non-Retina, jendela diperkecil. (10) Windows dan Linux menunggu Fase 7. |
| 2026-12-01 | Review Fable 5.2 high atas Prompt 2 dan perbaikannya | ✅ 5 MAJOR + 12 MINOR: semua dikerjakan kecuali yang dicatat | Review membangun mutan dan probe di worktree terpisah; tidak ada BLOCKER. Setiap perbaikan dibuktikan dengan tes yang merah tanpa perbaikannya (mutasi dijalankan, hasilnya di bawah). **(M1) `build.rs` hermes-text selalu kotor:** ia menyalin `i18n/` ke `OUT_DIR/i18n-src` di setiap build, dan `rune_i18n::codegen::generate` meminta Cargo mengawasi salinan itu, yang selalu lebih baru dari awal build; lima crate (hermes-text, -model, -ui, -native, hermes-desktop) dikompilasi ulang tiap kali. Kini tanpa fitur `pseudo` katalog dibaca langsung dari `i18n/`; dengan `pseudo` salinannya diberi tanggal 1980 (berkas dan folder; di Windows folder dibuka dengan backup semantics) sementara sumbernya tetap diawasi. Bukti: `cargo test --workspace --no-run -v` kedua kali setelah build mencatat 12 baris `Dirty`/`Compiling` dengan `build.rs` lama dan 0 dengan yang baru; `cargo build -p hermes-desktop` kedua kali juga 0. Langkah CI baru "a second build compiles nothing" (semua OS) gagal bila itu terulang. **(M2) Tes tata letak buta terhadap label yang lebih lebar dari induknya:** pendeteksi kini juga membandingkan setiap teks **dan setiap kontrol yang bisa difokus** dengan kotak isi setiap leluhur (kecuali yang menggulir ke samping), dengan jendela di kiri/kanan dan di bawah (bila tidak ada leluhur yang menggulir), dan menandai viewport gulir setinggi 0 pt; tes swa-uji baru untuk label di `row()`, kolom `.center()`, padding induk, keluar jendela samping dan bawah, kontrol terdorong keluar, viewport terhimpit, dan pengecualian penggulir samping. Tesnya kini ketat: tidak boleh ada temuan **sama sekali**, baik di `en` maupun `pseudo`, di tiga ukuran (960×640, 390×700, dan 960×400 sebagai jendela pendek), dan setiap temuan dicetak sekali beserta daftar scenenya (komentar lama mengaku "menamai" temuan `en` tetapi tidak mencetaknya). Luapan yang ditemukan dan diperbaiki: (a) "Version … is available" di sidebar (`.grow(1.0)` di `sidebar.rs`); (b) judul kartu sudo/install-sudo di lebar ponsel (`.wrap()` pada judul kartu); (c) tombol "Check for updates" keluar dari sidebar di semua scene 960×640 (baris tombol kini `.flex_wrap()`; tidak dilaporkan review); (d) "Archive" keluar dari header sesi di 12 scene 390×700 (pil model kini `.shrink()`; tidak dilaporkan review). Mutasi: membuang masing-masing dari keempat perbaikan, atau pemeriksaan induk/viewport di pendeteksi, membuat tes merah. **(m10) Dua cacat lama di `en`:** alasan gagal lampiran di 390 pt mendorong ✕ keluar jendela (chip kini `min_w(0).shrink()`, nama dan alasan terpotong dengan tooltip alasan lengkap; label a11y chip tetap memuat alasan utuh; satu golden berubah dengan sengaja: `composer-attachments@narrow`, dilihat sebelum `--update`: ✕ kembali di dalam jendela); kartu approval/clarify menghimpit viewport transcript sampai 0 pt (clarify di 960×400 dan frame pertama approval di 390×700): transcript kini `min_h(72)` dan bar composer menggulir (`shrink`, `min_h(0)`, `scroll` dengan stick-bottom) bila jendela terlalu pendek; tanpa gulir bar composer, tombol dan kolom pesan keluar di bawah jendela (mutan merah). Golden lain tidak berubah (50 scene). Akibat sampingan yang disesuaikan: elemen di dalam bar composer kini punya aksi a11y `scroll-into-view`, sehingga helper tes "tombol nonaktif" membaca status `disabled`, bukan "tanpa aksi". **(M3) Tes tidak sadar bila kalimat model/bridge berhenti diterjemahkan:** tes baru `in_another_language_no_sentence_of_ours_is_left_in_english` merender semua scene dan 9 keadaan (edit tanpa jawaban dari bridge, edit ditolak `stale_generation`, model ditunda, baca sesi gagal karena batas waktu, stop gagal "not connected", catatan di transcript, approval tanpa deskripsi, startup tanpa Hermes home, pemilih koneksi) lewat jalur model yang sebenarnya, dalam locale pseudo, dan gagal bila potongan kalimat `en` dari katalog (≥2 kata) masih tampil; tiap keadaan juga dibuktikan menampilkan kalimat katalog di `en` pada elemennya sendiri (tidak kosong). Mutan yang kini merah: `Failure::text()` mengabaikan `local`; empat view memakai `.english()` (chat ×2, transcript, composer); tes model kini memeriksa nama pesan (`Text::name()`), bukan bahasa Inggris, untuk `edit.revision_conflict`/`loading`/`confirm_again`/`deferred`/`model_refused`, `attach.image_kind`, `attach.image_too_big` (baru diuji), `turn.failed` (dua jalur, baru diuji); tes bridge memeriksa `call.not_connected`, `call.rebuilt`, `file.too_big`/`unreadable`, `connection.sealed_token` dan label `connection.this_device`. Kalimat yang ditulis ulang sebagai `Text::raw("…")`/`Failure::new("…")` di model/bridge kini juga ditangkap `check-strings`. **Tidak tertangkap:** pesan satu kata (mis. "Steering:") tidak punya potongan dua kata; kalimat yang tidak tampil di scene atau keadaan mana pun. Penghapusan pemanggilan bahasa di `main.rs` kini tidak relevan: bahasa dipilih bridge (lihat m8) dan diuji di sana. **(M4) Kalimat buatan kita yang masih Inggris:** dipindah ke katalog: dua `Failure::new` di bridge (`unconnected` kini memakai `call_failure(NotReady)`, pembangunan ulang memakai `call.rebuilt`); `edit.no_answer` kini menyisipkan kegagalan sebagai `Text` yang dirender dalam bahasa yang sama (`Msg` kini menerima nilai `Arg::{Plain, Number, Said(Text)}`); deskripsi approval bawaan "dangerous command" (`prompt.dangerous_command`; `Approval.description` kini `Text`); alasan bawaan "refused" (`edit.model_refused_no_reason`); label "This device" dari store (`Connection.label` kini `Text`: nama bawaan store yang sama dengan Electron, `hermes_store::registry::LOCAL_DEFAULT_LABEL`, dirender lewat katalog, nama yang diubah pengguna tampil apa adanya); dua pesan startup (kini `App.startup_failure: Text` yang dirender setiap frame, bukan String sekali jadi). `impl From<&str> for Text` dihapus (literal Inggris tak lagi satu `.into()` jauhnya). **Daftar "tetap Inggris" yang benar:** (1) *teks dari server/OS/pengguna, tidak diterjemahkan by design:* galat dan alasan gateway (`Failure` dengan `code`, `refusal` tanpa jenis yang dikenal, `turn` gagal dengan pesan server), judul dan isi sesi, deskripsi approval dari gateway, nama koneksi yang diberi pengguna, galat OS di dalam kalimat kita (`file.unreadable`, `startup.no_thread`); (2) *bukan teks tampilan:* "What do you see in this image?" adalah pesan ke model saat hanya gambar yang dikirim; server mencocokkan literal itu (`tui_gateway/session_history.py`) dan Electron mengirim hal yang sama, jadi sengaja tidak diterjemahkan (komentar di `composer.rs`); (3) *kalimat buatan kita di driver, belum dipindah (salah dilabel "diagnostik platform" sebelumnya):* alasan `Status::{Failed, WaitingForUpdate, SignInRequired, Reconnecting}` dari hermes-gateway/`ssh.rs` (`Could not reach … over SSH: …` dan kerabatnya), `resolve.rs` ("Hermes Agent is not installed…"), `remote.rs`, `oauth/session.rs`, `update_marker.rs`, `webapp.rs` ("Settings cannot be opened for an SSH host yet…", "Hermes could not open your browser…"), `update_check.rs` ("GitHub is limiting requests…"), bridge "the network runtime did not start: …", alasan jurnal/`Sending::{Refused, Uncertain, NotSent, Deferred}` (termasuk "not connected to a gateway" dari bridge) dan `RestFailure.message` (belum ditampilkan). Alasan belum dipindah: semuanya mengalir sebagai `String` lewat `hermes_gateway::Status` dan event jurnal, yang tidak punya tipe `Text`; memindahkannya berarti alasan bertipe di inti gateway dan jurnal, dicatat sebagai sisa untuk prompt yang membangun halamannya (Prompt 3 untuk koneksi/SSH, Prompt 12 untuk update/startup). **(M5) Lubang `check-strings`:** ditulis ulang dengan tokenizer: argumen yang ditampilkan (`text`, `label`, `placeholder`, `help`, `help_when_truncated`, `description`, `muted`, label `button`/`link`/`action`, termasuk templat `format!` di sana) gagal bila memuat huruf apa pun (satu kata huruf kecil, CJK tanpa spasi, kapital non-ASCII); di tempat lain di view, literal dengan spasi (escape `\n`/`\t` kini didekode), kapital Unicode, huruf non-ASCII, atau karakter yang tak dipakai kunci (`…`); templat `format!` di posisi tampil yang menyambung ≥2 nilai = kalimat dari potongan (menemukan satu di produksi: judul penyedia di menu model, kini `model.provider_sign_in`); pengecualian (`expect`, `panic!`, `assert*!`, `env!`, makro log) dicocokkan pada panggilan yang membungkus literal itu, bukan kata di barisnya; `i18n-ok` hanya dari komentar; `#[cfg(test)]` hanya memotong `mod` yang mengikutinya; awalan `b`/`br`/`c`/`cr`, komentar blok bersarang; pemindaian rekursif (melewati `tests/`); `crates/hermes-model/src` dan `platform/native/src` dipindai untuk `Text::raw`/`Text::Raw`/`Failure::new` dengan literal kalimat. Setiap probe review menjadi kasus tes. **Masih tidak terdeteksi** (ditulis juga di kepala `xtask/src/strings.rs`): kalimat yang dirakit saat berjalan dari potongan yang masing-masing sah (`concat`, `push_str` beberapa pesan seperti label a11y baris sesi "judul, running, open" yang dirakit dari pesan yang masing-masing membawa pemisahnya), teks yang sampai ke view lewat variabel atau helper yang tidak didaftar, `Debug` yang ditampilkan, dan kalimat driver di `String` (daftar M4 butir 3). **MINOR:** (m1) tes IME kini tiap kasus dimulai dengan teks di kolom ("halo ", "warna ", "Judul ") dan dijalankan dua kali, dengan dan tanpa komposisi: tanpa komposisi Enter/Esc yang sama harus mengirim/menghentikan/menjawab/menyimpan, jadi tidak ada lagi klaim yang kosong; klaim Esc di kolom judul dibuang (Esc memang tidak menutupnya). (m2) Tab/Up/Down/Left/Right/Home/End/PageUp/PageDown saat komposisi kini milik input method untuk **semua** kolom (`on_key_preview` di akar jendela memeriksa `App::composing()`), bukan hanya di `composer_key`; tes skenario persis: approval terbuka, kata pertama sedang dikomposisi di kolom pesan kosong, Tab tidak memindah fokus ke `approval-once` dan Enter berikutnya tidak menjawab approval (kontrol: tanpa komposisi Tab memang ke kartu); popover slash: Down/Up/Tab tidak menggeser sorotan atau mengambil completion. Mutan (guard dimatikan) merah. (m3) Korea kini 2-Set yang setia: ㅎ→하→한, ㄱ mengomit 한 dan membuka preedit ㄱ, →구→국, commit 국 ("한국"; komit suku kata diikuti preedit baru di kata yang sama). (m4) Kolom sandi: tes baru: preedit tidak membuatnya "sedang komposisi" (platform mematikan IME di kolom sandi), teks yang ditandai dan nilainya tidak pernah digambar sebagai teks, commit IME tidak masuk nilai, Enter mengirim persis yang diketik. Perilaku ini dipatok, bukan diubah: tidak terbukti bahwa platform nyata mengirim event IME ke kolom aman. (m5) Placeholder: build tes kini gagal (`hermes_text::{text, format, plural_format}`, dipakai `t!`/`tf!`/`tn!` dan `Msg::render`) bila sebuah `{{nama}}` tidak terisi atau sebuah nilai tak punya tempat di templat sumber; tes `every_locale_has_the_placeholders_of_the_source` untuk locale lain; dua tes `should_panic`. Mutasi `{{why}}`/`{{error}}`/`{{wait}}`/`{{message}}` dan nama argumen salah kini panik di setiap tes yang merender pesannya. Salah ketik di teks katalog (`chat.stale`) tetap hanya tertangkap golden/teks tes yang memeriksanya. (m6) `count!` dan `Msg::Count` dihapus; contoh doc yang menyebut kunci tak ada (`update.up_to_date`, `connection.connecting`) diperbaiki. (m7) Angka kini lewat i18n juga di `prompt.more_waiting`, `prompt.minutes/seconds`, `connection.reconnecting`/`still_trying` (`App::number`), `call.timed_out` dan `file.too_big` (`Arg::Number`); tes "attempt 1,234". (m8) Locale kini bisa diganti lewat `Event::LanguagesPreferred { tags }` (model menyimpan `State.languages`, `App::dispatch` menegosiasikan); bridge membaca pilihan tersimpan di `ui-preferences.json` dan bahasa sistem lalu mengirim event itu di batch pertamanya, sebelum daftar koneksi (tes bridge dengan store sementara); `main.rs` hanya mengirimnya sendiri bila bridge tidak bisa jalan. Sumber bahasa Electron dikoreksi (lihat atas). **Sisa:** `display.language` Electron belum dibaca (butuh pembaca YAML config profil di driver; pengguna yang mengatur Hermes ke bahasa Korea mendapat Rune dalam bahasa sistem); belum ada yang menulis kunci locale Rune (halaman Settings bahasa: Prompt 4); urutan "tersimpan dulu, lalu sistem" belum bisa dibuktikan menghasilkan bahasa lain karena baru ada `en`. (m9) `Failure` kini `Debug` manual: kode, panjang pesan, ada/tidaknya `data`, nama pesan lokal (tes: nama berkas dan teks gateway tidak tercetak). (m11) dua nama tes hermes-text yang menjanjikan lebih dari isinya diganti. (m12) `From<&str> for Text` dihapus; doc `setup` di `main.rs` kembali ke fungsinya. **Tidak dikerjakan, dengan alasan:** `system_languages` tetap diekspor ulang dari hermes-text (crate `rune-i18n` itu sendiri yang membawa dependensi `windows`/`objc2-foundation`/`web-sys` ke pohon hermes-model; check-portable lolos); aturan Rune bahwa locale yang tidak punya `.one` jatuh ke `.one` Inggris dicatat untuk saat terjemahan pertama ditambahkan. **Ukuran** (build rilis setelah perbaikan): 44.472.944 byte (+57.856 dari commit Prompt 2; +355.712, +0,81% dari sebelum i18n). **Cek:** fmt, clippy `-D warnings`, `cargo test --workspace` (semua lolos; `platform/native/tests/discover.rs` `a_restarts_after_turn_wait_is_attached_while_it_drains` sekali gagal di bawah beban suite penuh lalu lolos 3× sendiri: tes waktu proses, tidak terkait), check-portable `--strict`, check-drift, check-strings, parity-ledger `--check`, golden (50 cocok setelah satu pembaruan yang disengaja). **Tidak terbukti:** IME asli macOS (daftar cek manual di baris Prompt 2 tetap berlaku); perilaku bar composer yang menggulir di jendela pendek hanya diuji headless (gulir dengan trackpad dan fokus Tab ke kartu di jendela pendek belum dicoba di layar nyata). |
| 2026-12-01 | Prompt 3: navigasi, kit formulir, layar kelola koneksi | ✅ (setelah review di baris berikut; OAuth sampai berhasil, uji lokal "This device" dan IME asli belum terbukti) | **Navigasi:** `Route` (Chat, Settings(halaman)) di hermes-model, tombol Settings di sidebar (kini aktif sebelum gateway siap), judul window, kembali ke chat, lebar sempit bergantian (daftar halaman lalu isi), halaman yang belum native menampilkan penjelasan dan tombol "Buka Settings di browser" yang lama. **Kit formulir** (`hermes-ui/src/forms.rs`): kolom berlabel dengan bantuan dan galat per kolom, kolom rahasia aman dengan tombol lihat, dropdown yang bisa dipakai dengan keyboard, segmen, tombol "bekerja", banner, dialog konfirmasi modal (autofocus pada pilihan aman, tombol destruktif menunggu `SETTLE_S`). **Layar koneksi** (`hermes-model/src/connections.rs`, `hermes-ui/src/settings.rs`): daftar (lokal + tersimpan, cloud read-only), tambah/ubah/hapus SSH dan URL+token(+header, juga untuk OAuth), OAuth masuk/keluar/batal dengan status sudah-masuk, jadikan utama (termasuk perangkat ini), mode peluncuran, "Pakai sekarang", uji koneksi (SSH: `tickets --probe` dengan batas 45 s; remote: WebSocket dengan alasan kegagalan pertama, 401/403 disebut token ditolak, batas 15 s); token tersegel Electron tampil tersegel dan tidak pernah dibaca/ditulis ulang diam-diam (diuji byte demi byte lewat store bersama); mengubah koneksi yang sedang dipakai menyambung ulang bila kolom dial berubah (port `connectionDialFieldsChanged`), ganti nama tidak; daftar diperbarui bersama jawaban store (tanpa menunggu poll 2 s). Catatan "koneksi baru lewat Electron" di pemilih diganti tautan ke layar ini. **Sisa 2a yang ditutup:** dua entri SSH ke host yang sama (urutan `-O exit` vs `ensure`) kini diuji dan dua bug nyata ditemukan dan diperbaiki (lock `ensure` per socket kontrol, bukan per link; `-O exit` terakhir ditunggu oleh `ensure` berikutnya; plus `ensure` aman dibatalkan); Settings untuk host SSH; login OAuth di dalam app. **Bukti:** gerbang lokal hijau (fmt, drift, strings, ledger, clippy, test seluruh workspace, build kedua tanpa kompilasi, `check-portable --strict`, 67 golden, vitest terisolasi 4/4); `f2-bridge` terisolasi lulus dengan skenario Settings (tambah URL+token lewat event Settings, ganti nama tanpa redial, tambah header dengan redial pada epoch baru, daftar sesi ada lagi); tes native baru `tests/connections.rs` dan `tests/ssh_cancel.rs` (fake ssh/hermes, gateway palsu lokal); tes store bersama diperluas (`f1-store settings` menjalankan model form Settings, Electron membaca hasilnya, merah bila header tersegel ditimpa). Golden Settings dirender lebar dan sempit (daftar `NARROW` diperluas) dan dilihat satu per satu. **Tidak terbukti:** login OAuth sampai berhasil (membuka browser sistem, belum ada seam), jalur batal OAuth di bridge secara end to end, uji lokal "This device", jalur SSH tanpa `remoteHermesPath`, OpenSSH asli selain fake dan VPS, IME asli macOS di kolom koneksi (hanya headless), edit dari Electron/Webapp tidak memicu redial (hanya poll). Dilewati dari review: peringatan "perubahan belum disimpan" saat berpindah halaman. |
| 2026-12-01 | Review Fable 5.2 high atas Prompt 3 dan perbaikannya | ✅ 2 BLOCKING + 12 IMPORTANT + 12 minor, semua dibuktikan dengan probe gagal lalu diperbaiki (subagen Opus; saya memeriksa ulang gerbang dan mutasi B1/B2) | **BLOCKING:** klik ganda "Delete" mengonfirmasi hapus sebelum dialog terbaca (tombol destruktif jatuh di bawah tautan Delete; kini menunggu `SETTLE_S`, diuji menyapu offset scroll di 960x640 dan 390x700, merah bila `dialog_settled` selalu benar); mengosongkan kolom SSH opsional tidak mengosongkannya di store karena payload menghilangkan nilai kosong (kini selalu dikirim; diuji lewat hermes-store, merah bila dikembalikan; Electron punya cacat serupa). **IMPORTANT:** galat baris header tidak tampil; perangkat ini tidak bisa jadi primary lagi; edit koneksi aktif tidak redial; daftar basi 2 s dan buka ulang bisa menimpa; uji remote selalu 15 s tanpa alasan; jawaban simpan basi mengenai editor lain; dropdown tidak bisa dipakai keyboard; rahasia hilang diam-diam (ganti nama header, nama header yang ditolak store); hasil OAuth tak terlihat dan tak ada status; header tak bisa untuk OAuth; baris header meluap di lebar sempit; tes UI nyaris tak menguji perilaku (tujuh mutasi tak membuat tes merah; kini enam merah, satu setara: `.autofocus()` pada tombol aman karena tombol pertama sudah terfokus). **Minor yang diperbaiki:** galat melewati i18n (`check-strings` kini menangkap pembungkus yang meneruskan parameter ke `Failure::new`), `ensure` SSH tak aman dibatalkan, bidang galat store salah, sentuh-lalu-kosongkan kolom token memblokir simpan, hasil uji untuk setelan lama, simpan ganda, kode mati, nama a11y "In use", tautan Kelola di lebar sempit, alamat VPS asli di fixture (kini `vps.example`), panjang token di `Debug`. **Yang terbukti aman:** rahasia yang diketik tidak muncul di pohon a11y, `Debug`, atau pesan galat; token tersegel utuh; beralih token→OAuth menghapus token; fokus dialog dan jebakan Tab. Catatan proses: perbaikan juga menghapus `target/debug/incremental` (disk hampir penuh); pengujian mutasi dilakukan di salinan dan di pohon kerja dengan pemulihan byte demi byte. |

#### Sisa 2a → prompt 2b

| Butir "Sisa" dari log Fase 2a | Tujuan |
|---|---|
| Pemilih berkas native; tempel teks besar jadi lampiran; riwayat ArrowUp; "Edit" baris antrean (`prompt.replace_queued`); urutan ulang antrean | Prompt 9 |
| `commands.catalog` dan cache completion; slash command sebagai command (`/new`, `/skin`, `/resume`) | Prompt 9 |
| Teks yang diketik di composer menjawab clarify | Prompt 9 |
| Pintasan global Enter/Esc di kartu (hanya bila fokus bukan kolom teks) | **Prompt 9** (butir 4 teksnya; daftar awal Prompt 1 menaruhnya di Prompt 12). Prompt 12 hanya memasukkannya ke tabel pintasan |
| Diff untuk approval edit; kartu approval folder/situs | Prompt 9 |
| `vault.*` (permintaan server dan halaman) | Prompt 6 |
| Preset model (reasoning effort, fast, service tier, daybreak); filter menu model; menu/dialog model jadi overlay | Prompt 5 (menu model); 8 hanya bila preset memakai `session.mutate` yang sama |
| Pengelompokan tanggal/proyek/workspace, urutan manual, filter, pencarian (`query` pada cakupan stored), irisan cron/pesan, percakapan messaging tercampur | Prompt 11 |
| Pin yang lebih tua dari halaman yang dibaca (backfill) | Prompt 11 |
| Profile switcher; `profile` pada `Watch` dan panggilan sesi | Prompt 5 |
| Rename/arsip untuk sesi yang tidak terbuka (Electron memakai REST untuk baris lain) | Prompt 8 |
| `Command::Unwatch` untuk menutup sesi | Prompt 8 |
| Sesi baru (`session.create`: belum ada tombolnya) | Prompt 9 (`/new`) dan Prompt 12 (palette, pintasan) |
| Settings untuk host SSH | Prompt 3 |
| Login OAuth di dalam app (sekarang lewat app Hermes) | Prompt 3 |
| Dua entri SSH ke host yang sama (urutan `-O exit` vs `ensure`) belum diuji | Prompt 3 (layar koneksi bisa membuat keduanya) |
| Tidur/ganti jaringan bergantung pada jam sadar-tidur dan heartbeat driver, belum diuji dengan tidur sungguhan | Prompt 13 (daftar cek manual dogfooding 2b); bukan kode baru |
| VoiceOver belum diperiksa | Prompt 13 (daftar cek manual 2a dan 2b) |
| Kartu untuk sesi yang tidak terbuka tampil saat sesinya dibuka (sidebar menandainya) | Tidak dikerjakan: perilaku yang sama tersedia lewat tanda di sidebar; ditinjau saat dogfooding 2b |
| Steer dari klien lain tampil setelah baca ulang (tak ada event pembawa teks) | Tidak dikerjakan: batas server (event tidak membawa teks); berlaku juga di Electron |
| Input yang masih `Journaling` saat pindah koneksi: muncul sebagai `recovered` bila tulis jurnal jadi, hilang bila gagal | Tidak dikerjakan di 2b: keputusan 2a (jurnal per koneksi); ditinjau saat dogfooding 2b |
| Request server lama `approval`/`clarify` (wire non-canonical) tanpa kartu | Tidak dikerjakan: gateway tanpa session authority ditolak sejak Fase 1 |
| Timeline rail, hover time, reaksi, kartu file berubah, grup respons Electron; spinner beranimasi | Tidak dikerjakan di 2b: belum ada fase untuknya di rencana (tidak punya baris sendiri di buku paritas: bagian `chat/*`); Fase 8 bila diputuskan |
| Screenshot berdampingan dengan Electron | Tidak dikerjakan: akan memperlihatkan percakapan pribadi dan Electron dev memprovisikan `~/.hermes` |
| `f2-bridge` dijalankan manual (butuh instalasi Hermes yang bisa di-resolve) dan `all_33_vectors` hanya di CI | Tetap manual/CI: `f2-bridge` kini juga mencakup REST; Prompt 13 menjalankannya sebagai bagian bukti akhir |
| Payload bertipe masih derive `Debug` penuh (catatan 2a Prompt 1) | Selesai di Prompt 1: generator menyensor kolom kredensial |
| `read_capped` memblokir pada FIFO (catatan review 2a) | Prompt 9 (pemilih berkas membaca lewat batas waktu atau menolak yang bukan berkas biasa) |
| Kirim-saat-terputus lewat SSH dari app Rune sendiri belum diuji; keputusan bundle id masih menunggu | Prompt 13 (dengan izin pengguna untuk VPS); bundle id menunggu pengguna |
| `f2-bridge` kadang flaky pada start pertama home baru | Prompt 13 (ulangi dan laporkan) |
| Semua yang butuh Apple Developer ID (tanda tangan, notarisasi, dmg terpasang) | Menunggu pengguna; Prompt 13 butir 5 |
| Windows/Linux dan build universal | Fase 7 (di luar 2b) |

---

## Lampiran: riwayat revisi

- **rev. 1:** rencana awal (Electron → Rune, Bot Mode).
- **rev. 2:** full Rust (preview ke browser sistem, plugin WASM), inti portabel untuk web, iOS, Android.
- **rev. 3:** hasil review independen (Fable 5.2, effort high) yang diverifikasi ke kode:
  - audio Rune ternyata tidak cukup, jadi ditambah `AudioIo` (D8);
  - kontrak terdiri dari dua katalog tanpa `examples`; inventaris event lengkap dan fixture terekam;
  - 162 method older handler; aturan toleransi per fitur;
  - churn upstream dan kebijakan pembekuan;
  - kontrak store bersama dan kebijakan rahasia Electron;
  - OAuth native dan spike cloud;
  - inti tanpa async (`Send` / `!Send`); wake sekali per batch event;
  - Fase 2 dipecah menjadi 2a/2b dengan build macOS bertanda tangan lebih awal;
  - buku paritas;
  - gerbang go/no-go;
  - plugin ditunda;
  - keputusan D8–D13;
  - bagian cakupan (§0): server dan VPS tidak berubah.
- **rev. 4:** hasil review kedua (Mythos 5.2), diverifikasi ke kode, dengan pemakaian acuan Hermes di VPS:
  - Fase 2a mencakup koneksi tersimpan (SSH dan URL + token), bukan hanya gateway lokal;
  - SSH memakai kontrak resmi `attach` + `tickets --serve` lewat SSH, bukan `serve --isolated`;
  - dial utama memakai tiket `interactive` scope `host` dari `tickets --serve`, karena tiket `attach` terikat
    satu profile;
  - Bot Screen dimajukan menjadi Fase 4; group chat, relay, dan terminal menjadi Fase 5;
  - peredam gema untuk voice (D8, S7);
  - envelope `safeStorage` dan file token OAuth di store bersama;
  - codegen bertahap dengan daftar izin;
  - spike composer S9 dan kriteria memori yang jelas di gerbang D13;
  - jadwal dihitung ulang sebagai jumlah fase ditambah cadangan 15%, dan Fase 2b menjadi 6–9 minggu.
