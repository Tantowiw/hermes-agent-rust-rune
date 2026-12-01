# Prompt Fase 2b: chat lengkap (untuk Claude Code)

Jalankan berurutan, **satu prompt per sesi** (atau `/clear` di antaranya). Setiap prompt sudah memuat
konteks bersama di bawah, jadi sesi baru tidak perlu riwayat percakapan sebelumnya.

Status saat file ini dibuat (2026-12-01, branch `desktop-rune/plan`, setelah `0f64ffae4d`, CI hijau di kelima
job pada `955e8b5185`): Fase 2a selesai **kecuali dua syarat yang menunggu pengguna**: dogfooding beberapa hari
(`FASE2A-DOGFOODING.md`) dan dmg yang bertanda tangan + ternotarisasi (belum ada Apple Developer ID). Fase 2b
boleh dimulai sambil menunggu keduanya; temuan dogfooding yang **menghalangi** didahulukan (Prompt 1 membacanya).
Bukti 2a ada di "Log kemajuan Fase 2a" di IMPLEMENTATION-PLAN.md.

Tujuan Fase 2b (IMPLEMENTATION-PLAN.md, "### Fase 2b"): **alur chat, settings, dan onboarding tidak lagi
membutuhkan Webapp atau Electron.** Cakupan: layar kelola koneksi, Settings native inti (config + schema,
model/provider, profile, skill/toolset/MCP, vault), onboarding, window sesi terpisah, command palette, projects,
operasi sesi lengkap (branch, rewind, kompres, workspace), subagent/todo/usage, kerangka i18n (en dulu) dan uji IME
CJK. **Bukan 2b:** Bot Mode dan avatar (Fase 3–5), cron/routines (Fase 3), voice/file/git/preview (Fase 6),
paket Windows/Linux dan auto-update (Fase 7), billing/langganan (lewat Webapp), pet/starmap/learning/webhooks/tours
(belum dijadwalkan).

**Urutan baru (keputusan pengguna 2026-12-01: Fase 3 dimajukan, karena Hermes dipakai terutama lewat Bot Mode).**
Fase 3 (Bot Mode inti, `FASE3-PROMPTS.md`) dikerjakan setelah bagian 2b yang dibutuhkannya, lalu sisa 2b
dilanjutkan:
1. Prompt 1, 2, 3 (selesai atau sedang berjalan).
2. **Prompt 5** (model/provider/profile): `profiles.*` dan pemilih model dipakai dialog bot.
3. **Prompt 9** (composer dan slash command sebagai command, `commands.catalog`): Bot Chat mengarahkan `/new` ke
   `/compact`.
4. **Prompt 8a**: hanya `session.mutate` kompres dari Prompt 8 (dipakai `/compact`). Cabang, rewind, dan workspace
   tetap Prompt 8b.
5. **F3-1 … F3-6** (`FASE3-PROMPTS.md`), termasuk dogfooding Bot Mode oleh pengguna.
6. Sisa 2b, urutan semula: Prompt 4 (Settings config/schema/env/tampilan), 6 (capabilities, vault), 7 (onboarding),
   8b, 10 (subagent/todo/usage), 11 (projects/sidebar), 12 (window terpisah, command palette), 13 (penutup).
   Prompt 13 tidak lagi menulis `FASE3-PROMPTS.md` (sudah ada); ia menutup Fase 2b dan menulis `FASE4-PROMPTS.md`
   bila Fase 4 belum punya.
Fase 2b secara resmi baru tertutup setelah langkah 6; yang ditunda: Settings umum (Prompt 4), kemampuan dan vault
sebagai halaman (6; dialog bot memakai katalog hidup langsung), onboarding, window terpisah, command palette.

Urutan semula (berlaku dalam sisa 2b): 1 → 2 → … → 13.
- Prompt 7 (onboarding) dan Prompt 12 (window terpisah) menyebut keputusan yang sebaiknya Anda ambil sebelum
  memulainya; prompt itu akan bertanya bila belum.
- Prompt 13 butuh Anda memakai app untuk alur lengkap (dogfooding 2b) sebelum fase bisa ditutup.

---

## Konteks bersama (sudah disisipkan di setiap prompt)

```text
KONTEKS PROYEK
- Repo: /Users/tantowijauhary24/Documents/GitHub/hermesfork, branch desktop-rune/plan (remote origin; GitHub melaporkan repo dipindah ke Tantowiw/hermes-agent-rust-rune, push lewat redirect tetap jalan; jangan ubah konfigurasi remote tanpa izin). Workspace Rust di apps/desktop-rune (rewrite app desktop Electron ke Rust + Rune). Server Python Hermes tidak diubah; cakupan klien saja. apps/desktop (Electron + React) TIDAK diubah: ia referensi perilaku.
- Baca dulu: AGENTS.md (root), apps/desktop-rune/IMPLEMENTATION-PLAN.md (bagian "2.2 Prinsip", "Fase 2b", "4.1 Buku paritas", "6. Strategi pengujian", seluruh "Log kemajuan Fase 2a" termasuk baris review dan "Sisa", dan seluruh "Log kemajuan Fase 2b" termasuk tabel "Sisa 2a → prompt 2b" yang menentukan apa yang prompt ini harus menambahkan), apps/desktop-rune/PARITY.md (areanya), apps/desktop/ENGINEERING.md, apps/desktop-rune/README.md, lalu kode yang relevan.
- Toolchain: `export PATH=/opt/homebrew/opt/rustup/bin:$PATH` sebelum cargo.
- Arsitektur: crates/* adalah inti portabel sans-IO (tanpa async, IO, atau jam; crates/clippy.toml melarangnya) dan harus lolos `cargo xtask check-portable --strict` (wasm32, iOS, Android). Inti menerima Input + Millis dan mengeluarkan Effect (hermes-platform). Driver per platform di platform/* (platform/native = tokio).
- Yang sudah ada: hermes-platform, hermes-proto (kanal JSON-RPC), hermes-wire (tipe codegen OpenRPC + event manual), hermes-gateway (koneksi lokal/SSH/remote, tiket, reconnect, replay, journal input, REST dengan tiket `native-http` per percobaan, OAuth loopback/PKCE, control socket), hermes-store (registry koneksi, token OAuth, preferensi UI: modul murni; tulis ke disk di hermes-native::store), hermes-model (`step(&mut State, Event) -> Vec<Command>`: koneksi, daftar sesi, transcript, composer, lampiran, prompt approval/clarify, permintaan sudo/secret, edit sesi, cek update), hermes-ui (App + trait Port, tampilan Rune, `scenes::SCENES`), hermes-native (Driver, bridge thread tokio, store, kv, logging, webapp, update_check, ssh, resolve, remote), apps/hermes-desktop (wiring tipis), xtask (check-portable, gen-contract, check-drift, golden, package-macos, notarize-macos), spikes/gate (isolation, remote_isolation, f1-gateway, f1-journal, f1-record, f2-bridge dan `f2-bridge --prompts`).
- BELUM tersambung ke app: REST. Core hermes-gateway punya klien REST (tiket `native-http` baru per percobaan, CA sistem), tetapi model/bridge hanya memakai WebSocket. Settings Electron hampir semuanya REST (`/api/config`, `/api/config/schema`, `/api/env`, `/api/profiles`, ...; lihat apps/desktop/src/api/*.ts dan hermes_cli/web_routers/*.py). Prompt 1 menyambungkannya.
- Prinsip UI (plan §2.2): driver async di thread tokio sendiri; IO mendorong event ke antrian bersama dan membangunkan UI SEKALI; view tidak pernah memanggil jaringan; state murni di hermes-model; counter generasi dan identitas eksplisit menolak jawaban basi; fitur memeriksa ketersediaan method (`runtime.describe`, `-32601`) dan disembunyikan dengan penjelasan bila tidak dilayani. Model tidak punya IO, jam, atau id sendiri; baca berkas, buka browser, dan HTTP adalah Command ke bridge.
- Pelajaran Rune dan CI dari Fase 2a (jangan diulangi):
  * `El::autofocus` hanya untuk modal. Tombol terfokus ditekan Enter hanya dengan `press_on_return()` (sudah di widgets::button/link dan composer::action). Fokus dipindah lewat `Tx::focus(key, ring)`, dilepas lewat `Tx::blur()`; elemen terfokus yang hilang membuat Rune memindahkan fokus ke kolom teks pertama, jadi lepas fokus lebih dulu (`App::drive`).
  * `AppSpec::poll` menerima waktu absolut dan dipanggil tiap frame hanya bila ada pekerjaan; untuk waktu tunggu pakai `Tx::wake_at`. Semua lewat `App::drive(now, tx)`.
  * Popover/overlay adalah anak window (posisi `absolute` dalam koordinat window), bukan anak komponen.
  * Kartu atau layar yang menggantikan yang lain di tempat yang sama harus mengabaikan tekanan sesaat (SETTLE_S di prompts.rs): klik ganda tidak boleh menjawab hal berikutnya.
  * Rahasia: `TextEdit::secure`, `Sensitive<T>`, `Debug` yang hanya mencetak bentuk/panjang; nilai tidak masuk state, log, URL, atau argv. Teks pengguna yang harus dikembalikan bila permintaan gagal tidak boleh hilang.
  * Glyph/emoji di teks tampilan jatuh ke font cadangan sistem yang berbeda antar Mac dan menggagalkan golden: gambar bentuk, jangan ketik glyph.
  * Setiap elemen interaktif butuh peran dan nama; tes `every_control_of_every_scene_has_a_role_and_a_name` memeriksa SEMUA scene di `scenes::SCENES`. Scene baru = fungsi di crates/hermes-ui/src/scenes.rs + entri `SCENES` (+ nama di `NARROW` di xtask/src/golden.rs bila harus tahan di lebar ponsel).
  * FOKUS macOS (keputusan pengguna 2026-12-01; Windows dan Linux desktop kembali di Fase 7): CI hanya macOS dan Ubuntu, Windows dicabut dan tidak perlu di-compile atau diuji. Kode khusus macOS boleh, tetapi hanya di lapisan `platform/native` dan di balik `cfg(target_os = "macos")` (pemilih berkas native, Keychain, IME asli); inti portabel (crates/*) tetap tidak tahu OS dan tetap lolos `check-portable --strict`. Jangan menambah `unix`-only yang merusak build Ubuntu.
  * Tombol/elemen baru yang menggantikan konten harus diuji dengan jeda animasi (`rt.frame(0.5)` sebelum menekan) dan helper `settle_card`/`drive` di crates/hermes-ui/src/tests.rs.
- Verifikasi UI headless: tiap layar punya scene dengan STATE FIXTURE (bukan gateway hidup): `cargo run -p hermes-desktop -- --snap PNG --scene NAMA --size 960x640` (build debug), `--tree` untuk peran/label; skrip dan tes `Runtime` untuk alur kritis. Golden PNG (`cargo xtask golden [--update]`, dikunci ke macOS) dijalankan di CI macOS; lihat PNG-nya sendiri (Read) sebelum `--update`, dan jangan memperbarui golden untuk menutupi perubahan yang tidak disengaja.
- Cek wajib sebelum commit: `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace --no-fail-fast -- --skip all_33_vectors` (tes control-socket butuh Python dengan dependensi gateway dan hanya jalan di CI), `cargo xtask check-portable --strict`, `cargo xtask check-drift`, `cargo xtask golden` (macOS).
- Uji terhadap gateway sungguhan HANYA terisolasi: spikes/gate/src/isolation.rs (HERMES_HOME dan HOME sementara, env_clear + allowlist, LLM tiruan tools/mock_llm.py, mode `script`). Gateway: Hermes terpasang (`~/.local/bin/hermes`) atau checkout ini. Jangan sentuh ~/.hermes, jangan pakai API key. Setelah selesai verifikasi: tidak ada perubahan di ~/.hermes, tidak ada job launchd hermes.runtime, proses, atau direktori sementara tersisa (termasuk `hermes-gw-*` di TMPDIR). Jangan set HERMES_DISABLE_LAZY_INSTALLS. Skenario baru ditambahkan ke f2-bridge (atau spike baru) agar bisa diulang.
- Vitest app Electron: SELALU set `HERMES_PYTHON` (python dengan dependensi Hermes) dan `HERMES_HOME` sementara; tanpa itu global-setup memprovisikan ±800 MB ke ~/.hermes. Node 26 (/opt/homebrew/opt/node@26/bin) dan pnpm 12.15.0 lewat corepack.
- VPS uji: ubuntu@43.134.18.213, kunci ~/.ssh/id_ed25519 (BatchMode). Menjalankan Hermes produksi (hermes-gateway.service, hermes-gateway-aisyah.service, hermes-dashboard.service, worker cron): uji hanya di ~/hermes-rune-test-<pid> lewat spikes/gate/src/remote_isolation.rs, jangan pernah stop/restart layanannya. Ambil potret baca-saja VPS sebelum dan sesudah (unit + pid, hash config.yaml dan .env, daftar profil, folder uji) dan bandingkan. Tanyakan saya dulu sebelum menjalankan perintah apa pun di VPS.
- Keamanan: jangan pernah meminta atau memakai password (prompt sudo/secret/vault dari Hermes adalah input PENGGUNA di UI; tidak pernah diisi otomatis, dicatat, atau disimpan). SSH hanya dengan kunci yang sudah ada. Tiket, token, header rahasia, jawaban secret/sudo, dan nilai env/kredensial selalu Sensitive dan tidak boleh masuk log. Pengguna tidak memakai Hermes Cloud: jangan membangun atau menguji alur Nous Portal/cloud; entri `cloud` di registry ditampilkan tetapi tidak diedit.
- Identitas rilis: jangan pernah memakai identitas, bundle id, atau feed Nous Research. Bundle id bawaan io.github.tantowiw.hermes-rune (xtask/src/package.rs). Belum ada Apple Developer ID: jangan mengklaim notarisasi/tanda tangan bekerja.
- ALUR KERJA per bagian: implementasi + tes kontrak perilaku (dan scene/golden untuk UI) → review oleh subagent model Fable 5.2 dengan effort high (beri dia kode dan referensi Electron/React/Python, bukan kesimpulanmu; minta probe dan mutasi untuk memastikan temuan) → perbaiki temuannya → update "Log kemajuan Fase 2b" di IMPLEMENTATION-PLAN.md (buat bagiannya di Prompt 1) → commit (pesan jelas, akhiri dengan baris atribusi yang diminta Claude Code) → push → tunggu CI hijau (`gh run watch` untuk workflow desktop-rune.yml) → baru lanjut. Jika CI merah, perbaiki dulu; job macOS yang dibatalkan tanpa langkah (runner tidak tersedia) dijalankan ulang dan dilaporkan, jangan dianggap hijau. Bila pengguna meminta review ditunda ke akhir, itu berlaku hanya untuk sesi itu.
- Setiap temuan, keputusan, dan "sisa" dicatat jujur di log (apa yang terbukti, apa yang tidak dan kenapa).
- Jawab saya dalam Bahasa Indonesia.
```

---

## Prompt 1: Pembukaan Fase 2b, REST sampai ke app, buku paritas

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: siapkan Fase 2b.
1. Bekukan commit referensi upstream untuk Fase 2b (plan §7): catat commit `main` yang dipakai sebagai referensi perilaku Electron/React/Python di bagian baru "Log kemajuan Fase 2b", beserta sumber referensi tiap area (apps/desktop/src/app/{settings,capabilities,profiles,command-palette,session,...}, src/api, src/store, electron/*, hermes_cli/web_routers).
2. Baca catatan dogfooding Fase 2a bila ada (FASE2A-DOGFOODING.md diisi pengguna, desktop.log) dan perbaiki dulu semua yang menghalangi. Tulis di log apa yang ditemukan dan apa yang diperbaiki; bila belum ada catatan, katakan itu.
3. Sambungkan REST ke app. Model: `Command::Rest { tag, request }` dan `Event::RestAnswered`/`Answered` (hasil bertipe atau Failure dengan status), tanpa IO; bridge: pakai klien REST hermes-gateway (tiket `native-http` baru per percobaan untuk gateway lokal; port teruskan SSH; remote dengan token atau OAuth sesuai `Gateway::remote`). Tiru aturan Electron per jenis koneksi (apps/desktop/src/api/client.ts, electron/*): timeout, retry, refresh OAuth saat 401, header, parameter `profile`. Tes: unit bridge dengan server HTTP lokal palsu (kasus 200/401/403/404/5xx/timeout, tiket tidak pernah dipakai dua kali), dan uji terisolasi terhadap gateway sungguhan (mis. GET /api/status dan GET /api/config) di f2-bridge.
4. Buat `cargo xtask parity-ledger` (sisa Fase 0 langkah 7) yang menghasilkan PARITY.md dari apps/desktop/src/app/*, plugin bawaan, dan keluarga method gateway (OpenRPC + rest router), dengan status per area: fase target, "di luar cakupan", atau "belum dijadwalkan" (tabel di plan §4.1 jadi titik awal). Tambahkan sebagai pemeriksaan drift di CI. Pakai ledger untuk memastikan setiap area 2b di prompt berikut tercakup dan mana yang sengaja tidak.
5. Tambahkan ke contract/allowlist.txt semua method dan event 2b yang belum bertipe (keluarga `onboarding.*`, `setup.*`, `profiles.*`, `vault.*`, `skills.*`, `toolsets.*`, `tools.*`, `mcp.*`, `projects.*`, `project.facts`, `subagent.*`, `usage.bars`, `insights.get`, operasi `session.*` untuk branch/rewind/compress/workspace, `commands.catalog`), jalankan `cargo xtask gen-contract`, dan rekam frame nyatanya dengan `cargo xtask record-fixtures` (isolasi + LLM tiruan; REST direkam bila perlu lewat spike) dengan tes parse terhadap fixture. Putuskan dan catat kebijakan field wajib (strict vs longgar per baris) untuk hasil yang diparse; sisa 2a: `hermes_wire::rows`.
6. Buat tabel "Sisa 2a → prompt 2b" di log Fase 2b: setiap butir "Sisa" dari log Fase 2a (Prompt 3–8) diberi prompt tujuan di bawah atau alasan eksplisit tidak dikerjakan. Daftar awal: pemilih berkas native, tempel teks besar jadi lampiran, riwayat ArrowUp, "Edit" baris antrean (`prompt.replace_queued`), `commands.catalog` dan cache completion, teks yang diketik menjawab clarify, urutan ulang antrean, slash command sebagai command (Prompt 9); preset model (reasoning effort/fast/service tier), menu/dialog model sebagai overlay, filter menu model (Prompt 5 dan 8); pengelompokan/pencarian/filter sesi, pin lebih tua dari halaman, rename/arsip untuk sesi yang tidak terbuka, `Command::Unwatch`, profile switcher (Prompt 5 dan 11); diff untuk approval edit, kartu approval folder/situs, `vault.*` (Prompt 6 dan 9); pintasan global Enter/Esc di kartu (Prompt 12); Settings untuk host SSH, login OAuth di dalam app (Prompt 3 dan 4); timeline rail, hover time, reaksi, grup respons (Fase 8 atau tidak dikerjakan).
Tiap butir: tes kontrak yang merah tanpa perbaikannya.
```

---

## Prompt 2: Kerangka i18n (en dulu) dan uji IME CJK

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: semua teks yang dilihat pengguna keluar dari katalog, sebelum layar baru menambah ratusan string.
1. Pakai crate `rune-i18n` di rev Rune yang dipatok (crates/rune-i18n: katalog JSON datar per locale dihasilkan saat build, kunci dicek saat kompilasi lewat `Key::named`, templat `{{nama}}`, plural CLDR, format angka/daftar ICU4X, deteksi locale `system_languages` + `negotiate`). Periksa dulu: ia harus tetap lolos `check-portable --strict` (wasm32, iOS, Android) dan tidak membengkakkan binary berlebihan (laporkan ukuran sebelum/sesudah). Bila tidak cocok, jelaskan dan usulkan alternatif sebelum melanjutkan.
2. Katalog `en` di crates/hermes-ui (mis. i18n/en/*.json per area); macro/fungsi pendek untuk mengambil teks; locale aktif di `App` (state murni, bisa diganti lewat Event, dibaca dari preferensi UI bersama `ui-preferences.json` bila ada kuncinya; pilih nama kunci yang tidak bentrok dengan Electron, lihat apps/desktop/src/lib/ui-preferences).
3. Pindahkan SEMUA string tampilan Fase 2a ke katalog (hermes-ui: connection, sidebar, chat, composer, prompts, transcript, model_menu, status; juga teks status buatan model/driver yang ditampilkan apa adanya). Teks dari gateway (judul sesi, isi pesan, alasan galat server) tetap apa adanya. Plural dan angka lewat i18n (mis. "3 queued", "+2 more waiting", ukuran/waktu).
4. Penjaga: `cargo xtask check-strings` (atau tes) yang gagal bila view memanggil `text(...)`/`label(...)`/`placeholder(...)` dengan literal string di luar katalog (pengecualian eksplisit bertanda dengan alasan, mis. glyph panah). Masukkan ke CI.
5. Golden tidak boleh berubah (locale en). Tambahkan satu locale uji "pseudo" (mis. teks diperpanjang 40% dengan penanda) hanya untuk tes tata letak: scene utama dirender dengannya di dua ukuran dan dicek tidak ada teks terpotong di luar yang memang `truncate()`.
6. IME CJK: perluas uji headless composer (spike S9 sudah mencakup Jepang) ke Mandarin (pinyin) dan Korea (komposisi Hangul): preedit tidak masuk teks, commit masuk, Enter dan Esc saat komposisi tidak mengirim/menghentikan, kolom Other (clarify) dan kolom rename ikut. Tulis daftar cek manual IME asli di macOS (posisi jendela kandidat di caret, ganti sumber input di tengah komposisi) di log untuk dijalankan sebelum rilis; jangan klaim terbukti bila hanya headless.
```

---

## Prompt 3: Navigasi, kit formulir, dan layar kelola koneksi

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: kerangka layar untuk Settings, dan layar pertama di atasnya: kelola koneksi. Dari "Sisa 2a": dua entri SSH ke host yang sama (urutan `-O exit` vs `ensure`) belum teruji dan layar ini bisa membuatnya, jadi ujilah; login OAuth di dalam app dan Settings untuk host SSH juga di sini.
1. Navigasi: `Route` di hermes-model (Chat, Settings(subhalaman), dan seterusnya), tombol di sidebar, judul window, kembali ke chat, tahan di lebar sempit (daftar/halaman bergantian seperti chat). Kerangka halaman Settings dengan sub-navigasi samping (pola apps/desktop/src/app/settings). Halaman yang belum native menampilkan penjelasan dan tombol "Buka Settings di browser" yang sudah ada (jangan hapus: jalur cadangan untuk area di luar cakupan).
2. Kit formulir di hermes-ui (dipakai semua layar berikutnya): kolom berlabel dengan teks bantuan dan galat per kolom, kolom rahasia dengan tombol lihat (secure, tidak masuk state/log), dropdown/pemilih, saklar, segmen, tombol dengan keadaan "bekerja", dialog konfirmasi modal (`El::modal` dengan autofocus pada pilihan aman), banner hasil. Semua beraksesibilitas penuh dan beruji (a11y test, keyboard-only).
3. Layar kelola koneksi: daftar (lokal + tersimpan), tambah/ubah/hapus/uji untuk SSH (host, user, port, keyPath, remoteHermesPath, remoteProfile), URL + token (+ header tambahan), dan OAuth (masuk lewat loopback/PKCE yang sudah ada di hermes-gateway; refresh; keluar). Entri `cloud` ditampilkan read-only. Aturan dari store bersama (hermes-store sudah punya `save_connection`, validasi, duplikat, label unik, `primary`/`launchMode`/`lastUsed`); amplop token `safeStorage` yang tersegel ditampilkan sebagai tersegel dan bisa diganti dengan nilai baru, tidak pernah dibaca atau ditulis ulang diam-diam. "Jadikan utama", mode peluncuran, "Pakai sekarang" (ganti koneksi aktif). Uji koneksi: tiru apps/desktop/src/components/remote-setup/use-remote-connection-test.ts dan `tickets --probe` untuk SSH, dengan hasil dan alasan yang jelas dan batas waktu. Referensi: apps/desktop/src/app/settings/connections-registry.tsx, electron/gateway-connections-store.ts, src/store/connections.ts.
4. Hapus catatan "koneksi baru ditambahkan lewat app Electron" di pemilih; pemilih menautkan ke layar ini.
5. Tes: model (alur formulir, validasi, simpan/gagal), scene dan golden tiap keadaan (daftar, tambah SSH/URL/OAuth, galat, uji berjalan/berhasil/gagal, konfirmasi hapus), tes store bersama diperluas (tulis dari Rune, baca oleh Electron lewat tests-js/electron-store.test.ts, termasuk entri tersegel), dan uji terisolasi: tambah koneksi lokal/URL ke store sementara, ganti koneksi aktif, dan lihat app terhubung ke gateway terisolasi.
```

---

## Prompt 4: Settings, config + schema, env, tampilan

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: halaman Settings yang memakai REST (Prompt 1) dan kit formulir (Prompt 3).
1. Config: ambil `/api/config/schema`, `/api/config`, `/api/config/defaults` (`include_defaults`, `preserve_language`) dan hasilkan formulir dari schema, mengikuti aturan apps/desktop/src/app/settings/config-field.tsx, config-settings.tsx, config-subpages.ts dan apps/desktop/src/api/config.ts: tipe kolom (teks, angka, bool, pilihan, daftar, objek bersarang, rahasia), kategori/sub-halaman, pencarian, penanda perubahan, setel ulang ke default, simpan, galat validasi dari server per kolom, konflik penulisan. Aturan murni (schema → bentuk kolom, nilai ↔ teks, diff) di hermes-model; tidak ada IO di sana.
2. Env/kredensial: `/api/env` (daftar, set, hapus, `/api/env/reveal`), mengikuti env-credentials.tsx dan credential-key-ui.tsx. Nilai adalah `Sensitive`; "lihat" memanggil reveal dan menyembunyikannya lagi setelah batas waktu atau ganti halaman; tidak pernah masuk log, `Debug`, atau URL.
3. Tampilan: tema (terang/gelap/sistem), font chat, locale (dari Prompt 2), disimpan di `ui-preferences.json` bersama dengan kunci yang tidak bentrok dengan Electron (lihat apps/desktop/src/lib/ui-preferences dan gateway-settings).
4. Semua halaman bekerja per profil bila REST-nya memakai parameter `profile`; pilih profil aktif lewat state yang sama dengan sidebar (Prompt 5 menambah pemilihnya; di sini pakai profil koneksi).
5. Tes: model (schema → kolom untuk setiap tipe di fixture REST yang direkam, simpan/konflik/validasi), scene dan golden (kategori, pencarian, galat, kolom rahasia tersembunyi/terlihat), uji terisolasi: ubah satu nilai config lewat UI dan baca ulang; periksa config.yaml di HERMES_HOME sementara hanya berubah pada kunci itu (dan komentarnya sesuai perilaku server); env set/hapus dan nilainya tidak tercetak di log desktop.log.
```

---

## Prompt 5: Model/provider, kredensial provider, dan profil

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: model dan provider, lalu profil.
1. Halaman Model & provider (inti): `model.options`, `model.save_key`, `model.disconnect`, daftar provider dengan status masuk, kunci API, dan login OAuth provider lewat browser sistem (router hermes_cli/web_routers/oauth.py, models.py; Electron: apps/desktop/src/app/settings dan api/models.ts), model bawaan. Lanjutan bila waktu cukup, kalau tidak catat sebagai sisa: endpoint khusus (custom-endpoints-settings.tsx), model cadangan (fallback-models-field.tsx), baris tugas aux (aux-task-rows.tsx), routing delegasi (delegation-settings).
2. Menu model di chat naik dari panel ke overlay dan memuat preset (reasoning effort, fast, service tier; sisa 2a): lewat `session.mutate` (operasi `reasoning` dan sejenis di canonical-protocol.ts) dengan pagar revisi/generasi yang sudah ada di edits.rs; filter menu model; konfirmasi model mahal tetap.
3. Profil: daftar, buat, ganti nama, hapus lewat REST dengan tiket `native-profile-create` dan `native-profile-registry` (aturan di canonical/REST: lihat Prompt 2 Fase 1 dan hermes-gateway rest), `profiles.describe/configure` untuk baca/atur. Pemilih profil di sidebar (sisa 2a): daftar dan sesi di-scope per profil (`profile` pada panggilan sesi dan `watch`), pindah profil tidak mengubah koneksi.
4. Tes: model (state provider/OAuth, alur pindah profil, preset), scene dan golden, uji terisolasi: simpan kunci API palsu lalu hapus, buat profil lalu hapus (tiket per percobaan), pindah profil dan daftar sesi menyesuaikan; OAuth provider diuji dengan server OAuth tiruan lokal (bukan akun nyata).
```

---

## Prompt 6: Capabilities (skill, toolset, tool, MCP) dan vault

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: kemampuan per profil dan brankas.
1. Capabilities inti (apps/desktop/src/app/capabilities ±16 rb baris; kerjakan intinya dan catat sisanya): skill (daftar, aktif/nonaktif, pasang/hapus bila REST-nya ada, `skills.manage`, `skills.reload`), toolset dan tool (`toolsets.list`, `tools.list/show/configure`), MCP (`mcp.catalog`, `mcp.servers.list/add/remove/test/status/set_api_key`, login OAuth MCP `mcp.servers.oauth.start/poll/callback/cancel` lewat browser sistem). Katalog marketplace, plugin pihak ketiga, dan konektor di luar MCP: catat sebagai sisa dengan fase tujuan di ledger.
2. Vault: `vault.list/add/remove/lock/unlock/sources/source.set/preview.fill` dan permintaan server `vault.unlock_prompt`, `vault.save_login`, `vault.code` (batas 120/180/180 s; Electron menanganinya, Rune belum): tambahkan ke `DESKTOP_SERVER_REQUESTS` hanya bila kartunya dibuat di prompt ini; ikuti aturan kartu sudo/secret (kolom tersembunyi, batal = balasan kosong, tanpa fokus otomatis yang mencuri ketikan, jeda penenang, tanpa log). Halaman vault: daftar, tambah, hapus, kunci/buka.
3. Semua tersedia per profil dan menyembunyikan diri dengan penjelasan bila method tidak dilayani (`-32601`).
4. Tes: model, scene dan golden, tes keamanan (nilai vault/kunci API tidak muncul di state/Debug/log; Cancel/Esc membalas kosong; request lama tidak menangkap ketikan baru), uji terisolasi: tambah server MCP palsu (proses stdio sederhana) lalu uji statusnya, aktif/nonaktif skill, tambah/hapus entri vault dengan sumber vault sementara.
```

---

## Prompt 7: Onboarding

```text
[tempel KONTEKS BERSAMA di sini]

SEBELUM MULAI: tanyakan saya satu keputusan: bila Hermes belum terpasang di komputer ini, apakah onboarding (a) hanya menjelaskan dan menawarkan menyambung ke gateway lain (URL/SSH), atau (b) juga menjalankan pemasangan Hermes untuk saya (Electron menawarkannya lewat `local-setup-offer.ts`; menjalankan installer berarti mengunduh dan mengeksekusi kode, jadi butuh persetujuan dan perlu dirancang dengan hati-hati). Rekomendasi: (a) di 2b.

TUGAS: first-run yang lengkap tanpa Webapp atau Electron.
1. Alur: `onboarding.state/start/skip/set_run`, `setup.status`, `setup.runtime_check`, dan permintaan server `setup_beat` (kartu dengan opsi; store/setup-beat.ts; batas 300 s), memilih provider dan model, kunci API atau OAuth provider lewat browser sistem (Prompt 5), pesan pertama. Salinan teks dari apps/desktop/src/i18n/en_onboarding.ts masuk katalog i18n (Prompt 2). Referensi: apps/desktop/src/app/ (cari onboarding, setup), components/remote-setup/first-run.tsx (menyambung ke gateway jauh pada first-run).
2. Keadaan khusus: Hermes belum terpasang, gateway menolak, tidak ada provider, profil baru yang baru pertama jalan (start dingin ±35 s: tampilkan kemajuan yang jujur), dan "lewati" yang tetap bisa dilanjutkan dari Settings.
3. Setelah selesai, tidak ada layar yang menyuruh membuka Electron/Webapp untuk menyelesaikan setup dasar.
4. Tes: model (state mesin langkah, lewati/ulang), scene dan golden tiap langkah, uji terisolasi dari HERMES_HOME KOSONG: jalankan onboarding sampai selesai dengan LLM tiruan (provider kustom ke mock) lalu kirim satu pesan; periksa config hasilnya; ulangi dengan "lewati".
```

---

## Prompt 8: Operasi sesi lengkap

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: semua yang dilakukan pengguna pada sesi lewat `session.mutate` selain judul/arsip/model (sudah ada).
URUTAN BARU: kerjakan dulu **8a**: hanya operasi kompres (`/compact`, header sesi) karena Bot Chat di Fase 3 memakainya; sisanya (cabang, rewind, workspace, sesi yang tidak terbuka) menjadi **8b** setelah Fase 3. Catat pemisahan ini di log.
1. **Wire (direkam di Prompt 1):** session authority menjawab `-32601` untuk `session.branch`, `.branch_whole`, `.compress`, `.cwd.set` dan `.workspace.move`; semuanya operasi `session.mutate` (`operation: branch | compress | rewind | workspace`, dengan `expected_revision`, `expected_generation` dan `request_id`; contoh nyata di `crates/hermes-wire/tests/fixtures/recorded-2b.json`, dan `apps/desktop/src/api/canonical-protocol.ts` menulis ulang nama lama menjadi mutasi). Operasi: branch (`session.branch`, `branch_stored`, `branch_whole`, dengan batas pesan), rewind (`target_message_id`; perhatikan jawaban yang hilang dan redial profil: tes-tes canonical-rewind-*.test.ts di apps/desktop/src/api), kompres (`session.compress`, fokus topik opsional; hasil ringkasan), workspace/cwd (`session.cwd.set`, `session.workspace.move`), dan rincian konteks (`session.context_breakdown`). Gunakan mesin edit yang sudah ada (crates/hermes-model/src/edits.rs: satu permintaan per niat, retry dengan id yang sama, pagar revisi dan generasi, konfirmasi bertoken) dan perluas, jangan duplikasi.
2. UI: menu aksi pada pesan (cabangkan dari sini, kembali ke sini, salin) dan pada header sesi (kompres, ganti workspace, rincian konteks), dengan konfirmasi untuk yang merusak (rewind) dan alasan bila ditolak. Tidak ada aksi yang berjalan saat turn berjalan bila server menolak; tampilkan penjelasannya.
3. Sesi yang tidak terbuka: ganti judul dan arsip untuk baris daftar mana pun (sisa 2a; Electron memakai REST untuk baris lain), `Command::Unwatch` untuk menutup sesi.
4. Tes: model untuk tiap operasi (revisi basi, konfirmasi, jawaban hilang lalu retry persis), scene dan golden, uji terisolasi: branch lalu buka cabangnya, kompres, rewind, ganti workspace, dan sesi asli tetap utuh.
```

---

## Prompt 9: Composer lanjutan dan slash command

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: sisa composer dari Fase 2a.
1. Slash command sebagai command, bukan teks prompt: `commands.catalog` (kategori, skill, cache 1 jam per pemilik dan sesi), `complete.slash` dengan `replace_from`, kurasi daftar desktop (apps/desktop/src/lib/desktop-slash-commands.ts, desktop-slash-registry.json; jangan menyembunyikan ekstensi aktivasi pengguna), cara Electron menjalankannya (use-composer-submit.ts: slash saat sibuk jalan seketika, dengan lampiran ditolak), `/new` dan sejenisnya, `/skin`, `/resume` dari daftar sesi lokal. Cache completion path 15 detik.
2. Pemilih berkas native (`rune::FileDialogs`) untuk lampiran, tempel teks besar (> 3.000 karakter) jadi lampiran `.txt` dengan `title_preview` (large-paste.ts), tempel URL jadi referensi.
3. Riwayat panah-atas/bawah, Cmd+Shift+K mengambil baris antrean berikutnya, "Edit" baris antrean lewat `prompt.replace_queued` (hanya bila `controls` memuat `replace`), urutan ulang antrean lokal, teks yang diketik menjawab clarify (pemetaan ke pilihan tanpa peduli huruf besar; slash/lampiran melewati clarify).
4. Pintasan global Enter/Esc untuk kartu seperti Electron (hanya bila fokus tidak di kolom teks; `AppSpec::on_key` Rune; jangan pernah membuat Enter di composer menyetujui perintah) dan diff untuk approval edit (`payload.edit`), kartu approval folder/situs bila ada di kontrak.
5. Tes: model, scene dan golden (popover kategori, lampiran teks besar, baris antrean yang sedang diedit), tes keamanan (Enter di composer tidak pernah menjawab kartu), uji terisolasi: jalankan slash command nyata dan lihat hasilnya, lampiran teks besar sampai ke gateway, edit baris antrean.
```

---

## Prompt 10: Subagent, todo, usage, dan konteks

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: yang terjadi di dalam turn dan sesudahnya.
1. Subagent: `subagent.list`, `subagent.roster`, `subagent.tail`, `subagent.steer`, `subagent.interrupt` dan event subagent di stream (apps/desktop/src/store/subagents.ts): daftar subagent turn berjalan dengan status, ekor keluarannya, steer dan hentikan. Tampilkan di panel turn (dapat dilipat) tanpa membebani transcript; gunakan `virtual_rows` bila panjang.
2. Todo yang lebih lengkap dari daftar read-only 2a (status, urutan, penyelesaian), penggunaan: `usage.bars`, `session.account_usage`, `insights.get` ringkas, rincian konteks dari Prompt 8; angka token/biaya dengan format dari i18n.
3. Stabilkan performa: stream yang berisi banyak subagent dan tool tidak boleh melewati anggaran frame S1/S3 (perluas `f2-transcript` bila perlu, termasuk di CI).
4. Tes: model (event subagent berurutan/replay, tail yang terpotong), scene dan golden, uji terisolasi dengan LLM tiruan mode `script` yang memicu delegasi bila memungkinkan; bila tidak bisa dipicu, rekam frame nyata untuk fixture dan katakan terus terang bahwa jalur hidupnya belum teruji.
```

---

## Prompt 11: Projects dan sidebar yang kaya

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: mengelompokkan dan menemukan sesi. Dari "Sisa 2a": irisan cron dan pesan (sesi cron dan percakapan messaging) dipisah atau ditandai di sini, bukan di daftar tunggal.
1. Projects: `projects.list/get/create/delete/archive/set_active/set_primary/add_folder/remove_folder/tree/for_cwd/project_sessions/discover_repos/record_repos`, `project.facts` (apps/desktop/src/app, i18n projects; store/ terkait). Layar kelola project (folder, repo yang ditemukan, aktif/utama), dan sesi dikelompokkan per project.
2. Sidebar: pengelompokan (tanggal, project, workspace), pencarian (server mendukung `query` pada cakupan stored), filter, pin lebih tua dari halaman yang dibaca (backfill; sisa 2a), urutan manual, percakapan messaging yang tercampur dipisah atau ditandai; semuanya tetap `virtual_rows` dengan tinggi baris pasti.
3. Keadaan kosong dan galat yang jelas untuk tiap kelompok; aksesibilitas (pohon dengan peran, keyboard: panah, Enter, kiri/kanan untuk melipat).
4. Tes: model (pengelompokan stabil saat sesi bergerak, pencarian dengan jawaban basi ditolak, backfill pin), scene dan golden, uji terisolasi: buat project di folder sementara, sesi muncul di dalamnya, cari sesi berdasarkan kata, pin lama tampil.
```

---

## Prompt 12: Window sesi terpisah, command palette, dan pintasan

```text
[tempel KONTEKS BERSAMA di sini]

SEBELUM MULAI: periksa dukungan multi-window di Rune pada rev yang dipatok (crates/rune/src/window.rs, window/spec, README "Key routing") dengan spike kecil: dua window dalam satu proses berbagi satu `App`/state dan satu bridge, masing-masing dengan sesinya sendiri. Bila Rune belum mendukungnya dengan cukup, JANGAN memaksakan: laporkan temuan dan tanyakan saya (alternatif: satu window dengan tab/panel terpisah atau memulai proses kedua dengan bridge sendiri), baru kerjakan bagian window setelah saya memutuskan. Bagian command palette dan pintasan tidak bergantung padanya dan tetap dikerjakan.

TUGAS:
1. Window sesi terpisah (bila memungkinkan): buka sesi di window sendiri dari daftar atau menu; satu bridge dan satu koneksi dipakai bersama, `Watch` per sesi tidak ganda, pergantian koneksi menutup/menyesuaikan window anak, tutup window tidak mematikan app, ukuran dan posisi diingat.
2. Command palette (⌘K; apps/desktop/src/app/command-palette): aksi (sesi baru, cari sesi, buka Settings halaman X, ganti koneksi/profil/model, kompres, buka project), pencarian fuzzy, riwayat singkat, baris status; semua dari keyboard, tampil sebagai overlay (anak window), tema dan i18n; ekstensi aksi lewat tabel (bukan `if name ==`).
3. Pintasan: tabel pintasan tunggal (sesi baru, cari, fokus composer, pindah sesi sebelum/sesudah, buka palette, Settings), ditampilkan di palette dan petunjuk; bentrok dengan IME dan kolom teks dicek.
4. Tes: model (aksi palette, pencarian), scene dan golden (palette terbuka, hasil kosong, dua ukuran), aksesibilitas penuh (role listbox/option, keyboard), dan bila window terpisah dikerjakan: tes dua window berbagi state tanpa event ganda.
```

---

## Prompt 13: Penutupan Fase 2b

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: verifikasi semua syarat "Selesai jika" Fase 2b di IMPLEMENTATION-PLAN.md satu per satu, dengan bukti. Dari "Sisa 2a" dan log 2b: jalankan `f2-bridge` (kini juga REST; kadang flaky pada start pertama home baru, ulangi dan laporkan), sertakan tidur laptop dan ganti jaringan sungguhan dalam daftar dogfooding 2b, dan cek kembali kirim-saat-terputus lewat SSH dari app Rune sendiri (dengan izin saya untuk VPS).
SYARAT UTAMA: alur chat, settings, dan onboarding tidak lagi membutuhkan Webapp atau Electron.
1. Dari HERMES_HOME KOSONG terisolasi dan tanpa app Electron: onboarding sampai selesai, ganti provider/model, ubah config dan env lewat Settings, tambah koneksi (SSH ke VPS uji dengan izin saya, dan URL+token), buat profil, tambah server MCP, simpan entri vault, kirim pesan dengan lampiran dan slash command, branch/rewind/kompres, buat project, buka sesi di window terpisah (atau catat keputusan Prompt 12), semuanya otomatis (spikes/gate) dan hasilnya diperiksa di HERMES_HOME sementara.
2. Perbarui PARITY.md (`cargo xtask parity-ledger`): setiap area punya status, dan area yang masih mengharuskan Webapp/Electron tercantum eksplisit dengan alasan dan fase tujuan. Tombol "Buka Settings" hanya muncul untuk area itu.
3. Penjaga: `check-strings` hijau, a11y seluruh scene, golden di CI (macOS), anggaran performa (S1/S3 plus stream subagent), `check-portable --strict`, daftar cek VoiceOver 2a dan 2b (manual) dan IME CJK asli (manual) ditulis lengkap untuk saya jalankan sebelum rilis.
4. Dogfooding 2b: siapkan FASE2B-DOGFOODING.md (alur lengkap: onboarding di profil baru, Settings, koneksi, capabilities, projects, palette) dan minta saya menjalankannya; kumpulkan temuan dari desktop.log dan catatan saya; perbaiki yang menghalangi.
5. Status build rilis (Fase 2a prompt 8) bila Apple Developer ID sudah ada: jalankan alur rilis dan lampirkan buktinya; bila belum, katakan.
Untuk syarat yang belum terpenuhi, kerjakan atau laporkan dengan jelas apa yang kurang. Setelah semuanya hijau, minta review akhir Fable 5.2 high untuk seluruh Fase 2b, perbaiki, update plan (tandai Fase 2b selesai), commit, push, tunggu CI hijau, lalu ringkas apa yang siap untuk Fase 4 (Bot Screen; Fase 3 sudah dikerjakan lebih dulu, lihat "Urutan baru") dan, bila belum ada, susun FASE4-PROMPTS.md dengan format yang sama.
```
