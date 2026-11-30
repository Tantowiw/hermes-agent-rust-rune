# Prompt lanjutan Fase 1 (untuk Claude Code)

Jalankan berurutan, **satu prompt per sesi** (atau `/clear` di antaranya). Setiap prompt sudah memuat
konteks bersama di bawah, jadi sesi baru tidak perlu riwayat percakapan sebelumnya.

Status saat file ini dibuat (2026-11-30, branch `desktop-rune/plan`, commit `62fdbe1ad4`, CI hijau):
`hermes-proto`, `hermes-wire`, `hermes-gateway`, `hermes-store`, dan `hermes-native` (driver, attach,
tickets, store) sudah selesai dan di-review.

Urutan yang disarankan: 1 → 2 → 3 → 4 → 5 → 6 → 7 → 8. Prompt 4 (SSH) butuh alamat VPS Anda.

---

## Konteks bersama (sudah disisipkan di setiap prompt)

```text
KONTEKS PROYEK
- Repo: /Users/tantowijauhary24/Documents/GitHub/hermesfork, branch desktop-rune/plan. Workspace Rust di apps/desktop-rune (rewrite app desktop Electron ke Rust + Rune). Server Python Hermes tidak diubah; cakupan klien saja.
- Baca dulu: AGENTS.md (root), apps/desktop-rune/IMPLEMENTATION-PLAN.md (bagian "Fase 1" dan "Log kemajuan Fase 1"), lalu kode yang relevan.
- Toolchain: jalankan `export PATH=/opt/homebrew/opt/rustup/bin:$PATH` sebelum cargo.
- Arsitektur: crates/* adalah inti portabel sans-IO (tanpa async, tanpa IO, tanpa jam; crates/clippy.toml melarangnya). Inti menerima Input + Millis dan mengeluarkan Effect (hermes-platform). Driver per platform ada di platform/* (platform/native = tokio). Inti harus lolos `cargo xtask check-portable --strict` (wasm32, iOS, Android).
- Yang sudah ada: hermes-platform (Effect/Input/Sensitive), hermes-proto (kanal JSON-RPC), hermes-wire (tipe hasil codegen OpenRPC), hermes-gateway (discovery, tiket, reconnect, replay per sesi), hermes-store (registry koneksi, token OAuth, preferensi), hermes-native (Driver, attach, TicketServer, store). Spike: spikes/gate (modul isolation, bin f1-gateway).
- Cek wajib sebelum commit: `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo xtask check-portable --strict`, `cargo xtask check-drift`.
- Uji terhadap gateway sungguhan HANYA terisolasi: pakai spikes/gate/src/isolation.rs (HERMES_HOME dan HOME sementara, env_clear + allowlist, LLM tiruan tools/mock_llm.py). Jangan sentuh ~/.hermes, jangan pakai API key. Setelah selesai, verifikasi: tidak ada perubahan di ~/.hermes, tidak ada job launchd hermes.runtime, proses, atau direktori sementara tersisa. Jangan set HERMES_DISABLE_LAZY_INSTALLS.
- Keamanan: jangan pernah meminta atau memakai password. SSH hanya dengan kunci yang sudah ada di Mac ini. Tiket, token, dan header rahasia selalu dibungkus Sensitive dan tidak boleh masuk log.
- ALUR KERJA per bagian: implementasi + tes kontrak perilaku → review oleh subagent model Fable 5.2 dengan effort high (beri dia kode dan referensi Electron/Python, bukan kesimpulanmu) → perbaiki temuannya → update "Log kemajuan Fase 1" di IMPLEMENTATION-PLAN.md → commit (pesan jelas, akhiri dengan baris atribusi Co-Authored-By yang diminta Claude Code) → push → tunggu CI hijau (`gh run watch` untuk workflow desktop-rune.yml di branch ini) → baru lanjut. Jika CI merah, perbaiki dulu.
- Jawab saya dalam Bahasa Indonesia.
```

---

## Prompt 1: Resolusi lokal (binary `hermes`, `HERMES_HOME`, gerbang update, `code_sha`)

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: kerjakan bagian "Lokal" dari Fase 1, plus jam yang tetap berjalan saat sleep.
1. Resolusi binary hermes seperti Electron `resolveHermesBackend` (apps/desktop/electron/main.ts sekitar baris 4815, dan yang dipanggilnya): urutan pencarian, env var, PATH, kekhususan Windows. Hasilnya `HermesCommand` di platform/native (attach.rs). Ganti default spike yang sekarang memakai "hermes" polos.
2. Resolusi HERMES_HOME seperti `resolveDesktopHermesHome` / `normalizeHermesHomeRoot` / `platformDefaultHermesHome` (apps/desktop/electron/data-paths.mjs) dan twin Python `hermes_constants.get_hermes_home`. Hubungkan ke `Stores::for_hermes_home`. Aturan murni (tanpa IO) taruh di crate portabel jika masuk akal; pembacaan env/registry Windows di platform/native.
3. Gerbang update `.hermes-update-in-progress`: cari siapa yang menulisnya dan apa yang harus dilakukan klien selama file itu ada (jangan start/restart gateway, tampilkan status tunggu). Wujudkan sebagai status/alasan yang bisa dilihat UI, misalnya lewat DiscoverFailure atau Status di hermes-gateway.
4. Aturan code_sha: bila `Attach::is_stale()` (client_code_sha ≠ endpoint.code_sha), lakukan persis yang dilakukan Electron (restart owner yang basi hanya bila aturannya mengizinkan). Uji dengan CLI palsu seperti platform/native/tests/tickets.rs.
5. Ganti `Driver::now()` (sekarang std::time::Instant, berhenti saat macOS/Linux sleep) dengan jam yang tetap berjalan saat sleep: mach_continuous_time di Apple, CLOCK_BOOTTIME di Linux/Android, QueryInterruptTime di Windows. Lihat dokumentasi `Millis` di crates/hermes-platform/src/lib.rs. Workspace memakai `unsafe_code = "forbid"`, jadi pakai crate yang sudah teruji (misalnya `quanta` atau yang setara; periksa dulu apakah ia benar-benar suspend-aware di tiap OS) atau API std/libc yang aman.
Tambahkan tes kontrak untuk tiap aturan, lalu jalankan ulang `cargo run -p spike-gate --bin f1-gateway -- --hermes ~/.local/bin/hermes` (terisolasi) untuk memastikan tidak ada regresi.
```

---

## Prompt 2: REST dengan tiket `native-http`

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: bagian "REST" Fase 1.
1. Petakan endpoint REST yang dipanggil app Electron ke gateway lokal dan cara autentikasinya: tiket purpose `native-http` baru per request DAN per retry (header `X-Hermes-Gateway-Ticket`), plus `native-profile-create` (POST /api/profiles) dan `native-profile-registry` (PATCH/DELETE /api/profiles/<name>). Referensi: apps/desktop/electron/*.ts, gateway/runtime_bootstrap.py, hermes_cli/web_server.py dan web_routers, website/docs/developer-guide/.
2. Tambahkan efek HTTP sans-IO di hermes-platform (mis. `Effect::Http { op, request }` / `Input::HttpDone`/`HttpFailed`), dengan header rahasia sebagai Sensitive. Satu modul inti kecil (crate baru `hermes-rest` atau di hermes-gateway, pilih yang paling bersih) yang menyusun request, meminta tiket lewat MintTicket untuk setiap percobaan, dan menerapkan aturan retry.
3. Driver native: klien HTTP dengan CA sistem (reqwest + rustls-platform-verifier, atau setara; batas atas versi di Cargo.toml). Timeout jelas.
4. Tes: unit di inti (tiket baru per retry, tiket tidak pernah dipakai dua kali, error dipetakan benar) dan satu uji integrasi terisolasi terhadap gateway sungguhan (mis. daftar profil) di spikes/gate atau tests.
```

---

## Prompt 3: Remote URL (token dan OAuth loopback/PKCE)

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: bagian "Remote URL" Fase 1 (koneksi `kind: remote` dan `cloud` dari hermes-store).
1. Mode token: bangun dial remote dari `Stores::dial_snapshot` persis seperti Electron (`buildGatewayWsUrl` di apps/desktop/electron/connection-config.ts dan pemanggilnya): bentuk URL WebSocket, header tambahan, subprotocol, Origin, TLS dengan CA sistem. hermes-gateway saat ini hanya punya Discover lokal: tambahkan jalur remote yang tidak menjalankan `attach`, dengan Effect/Input baru bila perlu, tanpa merusak jalur lokal.
2. Mode OAuth (`authMode: "oauth"`): port alur Electron (apps/desktop/electron/native-token-store.ts, native-access-token*.ts, oauth*.ts, global-remote-session-route.ts): discovery, server redirect loopback 127.0.0.1, PKCE S256, pertukaran token, refresh, refresh saat 401, pemulihan (`oauth-auth-recovery`). Simpan lewat `Stores::sign_in` dengan `issued_by` = URL penerbit; jangan pernah mengirim token ke host lain. Logika alur (state machine, verifikasi state/PKCE) di crate portabel; server loopback dan pembukaan browser di platform/native.
3. Spike S8 (cloud) seperti tertulis di IMPLEMENTATION-PLAN.md, bila bisa diuji tanpa akun saya; jika butuh akun atau kredensial, berhenti dan tanyakan dulu, jangan memasukkan kredensial apa pun.
4. Tes: server OAuth tiruan lokal untuk alur lengkap (sukses, state salah, refresh, 401, re-point saat login berlangsung ditolak).
```

---

## Prompt 4: SSH ke VPS

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: bagian "SSH" Fase 1, prioritas karena gateway utama saya ada di VPS.
Host uji: <ISI: alias di ~/.ssh/config atau user@host[:port]>. Gunakan hanya kunci SSH yang sudah ada; jangan pernah meminta password, dan jangan mengubah apa pun di VPS selain yang dilakukan `hermes gateway attach --start` / `tickets --serve` biasa. Tanyakan saya dulu sebelum menjalankan perintah apa pun di VPS.
1. Port apps/desktop/electron/ssh-connection.ts mengikuti kontrak website/docs/developer-guide/gateway-ssh-clients.md: satu kanal SSH (ControlMaster/ControlPath milik app), pencarian binary hermes di host, `hermes gateway tickets --probe --json` (fallback untuk Hermes lama sesuai aturan klien 1), `attach --json --start` dan `tickets --serve --json` lewat SSH, port loopback diteruskan dengan `ssh -L`, remoteProfile, keyPath, port.
2. Di platform/native: `HermesCommand` yang bisa dijalankan lewat SSH (sekarang hanya lokal), dan Driver::with_discovery yang memakainya; URL hasil attach dipetakan ke port lokal hasil forwarding. Tangani putusnya kanal SSH (reconnect lewat backoff hermes-gateway yang sudah ada).
3. Jalankan ulang skenario F1 (kirim prompt → stream → putus → replay, setiap seq tepat sekali) lewat SSH ke host uji, dengan izin saya terlebih dahulu. Catat hasilnya juga sebagai "6b. Spike S2 lewat SSH" di log Fase 0.
```

---

## Prompt 5: Journal input dan identitas klien

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: bagian "Ketahanan" Fase 1.
1. Journal input yang tahan crash dan menghormati receipt admission, sesuai bagian durable submit di canonical-gateway-protocol.md (cari di website/docs atau apps/shared) dan implementasi Electron/renderer yang memakainya (`input_id`, admission_id, receipt). Syarat selesai: crash di tengah kirim → pesan tidak hilang dan tidak terkirim dua kali.
2. Aturan journal (status entri, kapan dikirim ulang, kapan dihapus) di crate portabel; penyimpanan file (atomik, 0600, di root data app) di platform/native. Pertimbangkan efek penyimpanan generik di hermes-platform agar web/mobile bisa memakai IndexedDB/penyimpanan lain nanti.
3. Identitas klien: pastikan `client.capabilities {client:{name,version}}` dan `source:"gui"` di session.create terkirim dari jalur produksi (bukan hanya spike).
4. Tes: unit untuk aturan journal, dan uji terisolasi terhadap gateway sungguhan yang mematikan klien di tengah kirim lalu memulai ulang (gunakan spikes/gate isolation).
```

---

## Prompt 6: Log dan panic hook

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: bagian "Log" Fase 1.
1. Cari di Electron di mana desktop.log ditulis, kebijakan rotasinya (ukuran/jumlah), apa yang dicatat, dan aturan redaksinya. Tiru untuk klien Rust (tracing + appender berotasi, atau setara dengan batas atas versi).
2. Wajib: target `tungstenite::handshake::client` tidak boleh pernah di level trace (request upgrade membawa tiket; lihat komentar di platform/native/src/driver.rs). Tambahkan tes yang membuktikan tiket/token/header rahasia tidak pernah muncul di log, termasuk dari Debug.
3. Panic hook yang menulis ke log lalu keluar dengan rapi.
4. Inti portabel tidak boleh bergantung pada IO untuk log; pilih pendekatan yang tetap lolos check-portable.
```

---

## Prompt 7: Fixture rekaman, 33 vektor control socket, kebijakan field wajib

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: syarat uji Fase 1 dan sisa Fase 0.
1. Langkah 5c `record-fixtures`: rekam frame nyata dari gateway terisolasi (pakai spikes/gate isolation + LLM tiruan) untuk method dan event di contract/allowlist.txt, simpan sebagai fixture, dan uji bahwa hermes-wire mem-parse semuanya.
2. Putuskan "Keputusan tertunda" di log Fase 0 (field wajib ketat vs longgar per baris) berdasarkan fixture itu; jelaskan pilihanmu dan terapkan di codegen (xtask/src/contract.rs) bila perlu, lalu `cargo xtask gen-contract` dan check-drift.
3. "Lolos 33 vektor control socket": temukan vektor ini di repo (cari "control socket" di tests/, website/docs, apps/desktop), lalu jalankan semuanya terhadap klien Rust.
```

---

## Prompt 8: Penutupan Fase 1

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: verifikasi semua syarat "Selesai jika" Fase 1 di IMPLEMENTATION-PLAN.md satu per satu, dengan bukti:
- 33 vektor control socket dan semua fixture rekaman lolos;
- uji integrasi terisolasi: kirim prompt → stream → putus → replay tanpa event hilang/ganda; crash di tengah kirim → tidak hilang, tidak ganda;
- koneksi yang disimpan app Electron muncul di klien Rust, dan app Electron tetap bisa membaca store setelah klien Rust menulisnya (termasuk entri safeStorage). Uji ini dengan tes Electron/vitest yang sudah ada (apps/desktop/electron/gateway-connections-store.test.ts dan sejenisnya) terhadap file yang ditulis Rust, di direktori sementara;
- uji yang sama lolos lewat SSH ke host uji.
Untuk syarat yang belum terpenuhi, kerjakan atau laporkan dengan jelas apa yang kurang. Setelah semuanya hijau, minta review akhir Fable 5.2 high untuk seluruh Fase 1, perbaiki, update plan (tandai Fase 1 selesai), commit, push, tunggu CI hijau, lalu ringkas apa yang siap untuk Fase 2a.
```
