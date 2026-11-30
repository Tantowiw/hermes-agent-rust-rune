# Prompt Fase 2a: chat tipis harian (untuk Claude Code)

Jalankan berurutan, **satu prompt per sesi** (atau `/clear` di antaranya). Setiap prompt sudah memuat
konteks bersama di bawah, jadi sesi baru tidak perlu riwayat percakapan sebelumnya.

Status saat file ini dibuat (2026-11-30, branch `desktop-rune/plan`, setelah commit penutup Fase 1, CI hijau
di kelima job): Fase 1 selesai. Klien gateway tanpa UI sudah lengkap: koneksi lokal, SSH, dan URL remote
(token/OAuth); replay per sesi; journal input yang tahan crash; store bersama dengan Electron; control socket;
`desktop.log`. Bukti dan sisa pekerjaan ada di "Log kemajuan Fase 1" di IMPLEMENTATION-PLAN.md.

Tujuan Fase 2a (IMPLEMENTATION-PLAN.md, "### Fase 2a"): app Rune yang Anda pakai **setiap hari untuk chat
dengan Hermes di VPS** tanpa membuka app Electron. Cakupannya sengaja sempit: satu window, pemilih koneksi
(lokal + koneksi tersimpan), daftar sesi, transcript, composer, approval/clarify/secret/sudo, ganti judul,
arsip, model picker, tombol "Buka Settings" ke Webapp, baseline aksesibilitas, dan build macOS bertanda tangan.
**Settings, onboarding, dan layar kelola koneksi tidak dibuat** (itu Fase 2b).

Urutan: 1 → 2 → 3 → 4 → 5 → 6 → 7 → 8 → 9.
- Prompt 8 butuh keputusan D9 dari Anda (nama app, bundle id, Apple Developer ID). Siapkan sebelum memulainya.
- Prompt 9 butuh Anda memakai app selama beberapa hari (dogfooding) sebelum Fase 2a bisa ditutup.

---

## Konteks bersama (sudah disisipkan di setiap prompt)

```text
KONTEKS PROYEK
- Repo: /Users/tantowijauhary24/Documents/GitHub/hermesfork, branch desktop-rune/plan. Workspace Rust di apps/desktop-rune (rewrite app desktop Electron ke Rust + Rune). Server Python Hermes tidak diubah; cakupan klien saja. apps/desktop (Electron + React) TIDAK diubah: ia referensi perilaku.
- Baca dulu: AGENTS.md (root), apps/desktop-rune/IMPLEMENTATION-PLAN.md (bagian "2.2 Prinsip", "Fase 2a", "6. Strategi pengujian", "Log kemajuan Fase 1" termasuk baris "Sisa Fase 1 → Fase 2a", dan "Log kemajuan Fase 2a"), apps/desktop/ENGINEERING.md, lalu kode yang relevan.
- Toolchain: jalankan `export PATH=/opt/homebrew/opt/rustup/bin:$PATH` sebelum cargo.
- Arsitektur: crates/* adalah inti portabel sans-IO (tanpa async, tanpa IO, tanpa jam; crates/clippy.toml melarangnya). Inti menerima Input + Millis dan mengeluarkan Effect (hermes-platform). Driver per platform ada di platform/* (platform/native = tokio). Inti harus lolos `cargo xtask check-portable --strict` (wasm32, iOS, Android).
- Yang sudah ada: hermes-platform, hermes-proto (kanal JSON-RPC), hermes-wire (tipe codegen OpenRPC + `hermes_wire::rows` untuk koleksi per baris; payload event terbuka), hermes-gateway (koneksi lokal/SSH/remote, tiket, reconnect, replay, journal input, REST, OAuth, control socket), hermes-store, hermes-native (Driver, attach, tickets, SSH, store, kv, logging, control), hermes-ui (shell kosong), apps/hermes-desktop (wiring tipis). Spike: spikes/gate (isolation, remote_isolation, f1-gateway, f1-journal, f1-record, f1-store; s1/s3/s9 untuk pola stream, transcript panjang, dan composer).
- Prinsip UI (plan §2.2): driver async di thread tokio sendiri; IO mendorong event ke antrian bersama dan membangunkan UI SEKALI, UI menguras antrian di `poll` (pola spike S1; jangan update per token). View tidak pernah memanggil jaringan. State app murni di crate baru crates/hermes-model (`step(state, event) -> effects`): merge jangan clobber, counter generasi untuk menolak respons basi, identitas sesi eksplisit. View di crates/hermes-ui. Setiap fitur memeriksa ketersediaan method (`runtime.describe`, `-32601`) dan disembunyikan dengan penjelasan bila tidak dilayani.
- Verifikasi UI headless: setiap layar punya scene Rune dengan STATE FIXTURE (bukan gateway hidup), dicek dengan `--snap` (PNG) dan `--tree` (termasuk peran/label aksesibilitas), plus skrip `--script` untuk alur kritis. Golden PNG dikunci ke runner macOS. Untuk tiap layar baru, simpan screenshot Electron dan Rune berdampingan (direktori yang disebut di log Fase 2a).
- Cek wajib sebelum commit: `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo xtask check-portable --strict`, `cargo xtask check-drift`.
- Uji terhadap gateway sungguhan HANYA terisolasi: spikes/gate/src/isolation.rs (HERMES_HOME dan HOME sementara, env_clear + allowlist, LLM tiruan tools/mock_llm.py, mode `script` untuk penalaran/tool/approval/clarify). Gateway bisa Hermes terpasang (`~/.local/bin/hermes`) atau checkout ini (wrapper `python -m hermes_cli.main` dengan dependensi dari uv.lock, seperti langkah CI "gateway integration"). Jangan sentuh ~/.hermes, jangan pakai API key. Setelah selesai, verifikasi: tidak ada perubahan di ~/.hermes, tidak ada job launchd hermes.runtime, proses, atau direktori sementara tersisa (termasuk `hermes-gw-*` di TMPDIR). Jangan set HERMES_DISABLE_LAZY_INSTALLS.
- Vitest app Electron: SELALU set `HERMES_PYTHON` (python dengan dependensi Hermes) dan `HERMES_HOME` sementara, karena global-setup-nya memprovisikan lingkungan dev ke ~/.hermes bila HERMES_PYTHON kosong. Butuh Node 26 (/opt/homebrew/opt/node@26/bin) dan pnpm 12.15.0 lewat corepack.
- VPS uji: ubuntu@43.134.18.213, kunci ~/.ssh/id_ed25519. Menjalankan Hermes produksi (hermes-gateway-aisyah.service, hermes-dashboard.service, cron): uji hanya di ~/hermes-rune-test-<pid> lewat spikes/gate/src/remote_isolation.rs, jangan pernah stop/restart layanannya. Tanyakan saya dulu sebelum menjalankan perintah apa pun di VPS.
- Keamanan: jangan pernah meminta atau memakai password (prompt sudo/secret dari Hermes adalah input PENGGUNA di UI, tidak pernah diisi otomatis, dicatat, atau disimpan). SSH hanya dengan kunci yang sudah ada. Tiket, token, header rahasia, jawaban secret/sudo selalu Sensitive dan tidak boleh masuk log.
- ALUR KERJA per bagian: implementasi + tes kontrak perilaku (dan scene/golden untuk UI) → review oleh subagent model Fable 5.2 dengan effort high (beri dia kode dan referensi Electron/React/Python, bukan kesimpulanmu) → perbaiki temuannya → update "Log kemajuan Fase 2a" di IMPLEMENTATION-PLAN.md → commit (pesan jelas, akhiri dengan baris atribusi Co-Authored-By yang diminta Claude Code) → push → tunggu CI hijau (`gh run watch` untuk workflow desktop-rune.yml di branch ini) → baru lanjut. Jika CI merah, perbaiki dulu. Jika job macOS dibatalkan tanpa langkah (runner tidak tersedia), jalankan ulang dan laporkan; jangan anggap hijau.
- Jawab saya dalam Bahasa Indonesia.
```

---

## Prompt 1: Pembukaan Fase 2a dan sisa Fase 1 yang harus beres dulu

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: siapkan Fase 2a dan selesaikan sisa Fase 1 yang menyentuh pengalaman harian.
1. Bekukan commit referensi upstream untuk Fase 2a (plan §7): catat commit main yang dipakai sebagai referensi perilaku Electron/React di "Log kemajuan Fase 2a", dan catat sumber referensi UI-nya (apps/desktop/src: api/canonical-*.ts dan test-nya, store/, components/chat, app/chat).
2. Dari baris "Sisa Fase 1 → Fase 2a":
   a. Penolakan berturut-turut: gateway yang selalu menolak upgrade (HTTP 403/401 dengan kredensial segar) dan token remote yang ditolak tidak boleh berputar di Reconnecting selamanya. Setelah N penolakan berturut-turut → Status::Failed atau SignInRequired dengan alasan yang jelas; jelaskan N dan bandingkan dengan perilaku Electron.
   b. Server request yang tidak ditangani UI ditolak otomatis (klien mengiklankan server_requests: true). Bentuknya: daftar method yang ditangani UI dikonfigurasi di Gateway; sisanya di-decline segera dengan pesan yang sama seperti Electron.
   c. Deadline call tidak ikut menghitung waktu tidur (setelah sleep > batas, call yang sedang jalan jangan langsung timeout; ikuti pola grace heartbeat).
   d. Tulis rotasi token yang gagal diulang; refresh tidak dibelanjakan bila store tidak bisa ditulis (store dari Hermes lebih baru).
   e. Debug `WsSendText`/`WsText`/`GatewayEvent`/`Output` hanya mencetak panjang/jenis frame, bukan isinya.
   f. Perkuat tes lemah yang disebut di sisa itu (replay error dengan frame parkir, akhir grace discovery, loop slice 1 s dan sleep di driver_ws).
3. Tambahkan ke contract/allowlist.txt semua method/event yang dipakai Fase 2a tetapi belum bertipe (mis. `session.title`, `session.archive` atau operasi `session.mutate` yang dipakai Electron untuk judul/arsip, `approval.request`/`clarify.request`/`approval.settled`/`clarify.settled` yang kini hanya di `hermes_wire::manual`). Event yang tidak ada di katalog OpenRPC diketik manual di hermes-wire dari frame rekaman (fixtures/recorded.json), dengan tes parse terhadap fixture.
Tiap butir: tes kontrak yang merah tanpa perbaikannya.
```

---

## Prompt 2: `hermes-model`, state app murni

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: buat crates/hermes-model (portabel, lolos check-portable), state app Fase 2a sebagai state machine murni.
1. Isi state: koneksi (daftar dari store, koneksi aktif, status gateway termasuk alasan Failed/UpdateInProgress/SignInRequired, "perlu login ulang" untuk envelope safeStorage), daftar sesi (dari session.list lewat hermes_wire::rows; baris rusak disisihkan dan dicatat), sesi terbuka (snapshot + transcript), turn yang sedang berjalan, composer (draf per sesi), input journal (Deferred/Uncertain/Refused/Admitted per input), prompt yang menunggu jawaban (approval, clarify, secret, sudo, display.install.sudo).
2. Transcript dari event: message.start/delta/complete, reasoning/thinking, tool.start/generating/complete dipasangkan lewat tool_call_id (ada di payload terbuka), todo.updated, status.update, session.info/usage, replay (replayed: true) dan ReplayGap (baca ulang sesi). Aturan dari apps/desktop/ENGINEERING.md: merge jangan clobber, generasi menolak respons basi, identitas sesi eksplisit.
3. Bentuk API: `step(&mut State, Event) -> Vec<Command>` (Command = panggilan ke hermes-gateway, mis. call/submit/watch/respond). Tidak ada IO, tidak ada jam selain Millis yang diberikan.
4. Tes: terjemahkan kasus dari apps/desktop/src/api/canonical-*.test.ts dan store/*.test.ts yang relevan sebagai tes perilaku; plus tes yang memutar ulang frame dari crates/hermes-wire/tests/fixtures/recorded.json melalui model dan memeriksa transcript akhirnya (teks lengkap, tool berpasangan, penalaran terpisah, approval/clarify muncul dan selesai).
```

---

## Prompt 3: Jembatan runtime, pemilih koneksi, dan status koneksi

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: hubungkan hermes-model ke gateway sungguhan di apps/hermes-desktop, dengan UI koneksi minimal.
1. Jembatan (pola spike S1): thread tokio memiliki Driver + Gateway per koneksi aktif; event dikumpulkan ke antrian bersama dan UI dibangunkan sekali; `poll` Rune menguras antrian ke hermes-model; Command dari model dikirim ke thread lewat channel. Satu Driver per Gateway (lihat dokumentasi Driver).
2. Pemilih koneksi sederhana: gateway lokal + koneksi tersimpan di store bersama (SSH, URL + token, OAuth yang sudah login). Tidak ada layar tambah/edit (Fase 2b); jelaskan di UI bahwa koneksi baru ditambahkan lewat app Electron. Koneksi terakhir dipakai (`lastUsed`) dibuka otomatis; pilihan disimpan lewat store yang sama.
3. Status koneksi yang jelas: menemukan/menyalakan gateway (start dingin bisa puluhan detik), menghubungkan ulang (dengan alasan terakhir), gerbang update, gagal permanen (dengan tindakan: coba lagi, buka Electron), perlu login ulang. Laptop tidur dan jaringan berganti harus pulih sendiri tanpa kehilangan pesan.
4. Tes: unit untuk jembatan (urutan, satu wake per batch); scene fixture untuk tiap status; uji terisolasi yang membuka app headless (atau binary uji) terhadap gateway sungguhan dan memastikan sesi tampil, lalu memutus socket dan melihat status pulih.
```

---

## Prompt 4: Daftar sesi dan transcript

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: layar utama baca-saja.
1. Sidebar daftar sesi (urutan, judul, sesi berjalan, pemuatan bertahap seperti Electron), pilih sesi = watch + resume; ganti judul dan arsip lewat operasi yang dipakai Electron (session.mutate dengan expected_revision, retry pada revision_conflict); model picker (model.options + operasi model) dengan konfirmasi model mahal seperti Electron.
2. Transcript: `virtual_rows` dalam scroll `stick_bottom` (pola spike S3), markdown streaming, blok kode (highlight bila Rune/rune-kit menyediakan; kalau tidak, monospace polos dan catat di sisa), tool pill (berjalan/selesai/error, bisa dibuka), penalaran/thinking yang bisa dilipat, todo, indikator turn berjalan, pemberitahuan replay gap.
3. Bandingkan dengan apps/desktop/src/components/chat dan app/chat untuk perilaku (bukan tampilan piksel); simpan screenshot berdampingan.
4. Tes: scene fixture (sesi kosong, transcript panjang 2.000 pesan, streaming di tengah, tool berjalan/error, penalaran, replay gap) dengan --snap/--tree; golden dikunci di macOS; anggaran performa S3 sebagai tes regresi.
```

---

## Prompt 5: Composer dan pengiriman

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: composer harian.
1. `text_input` dari spike S9: multi-baris dengan tinggi otomatis, Enter kirim / Shift+Enter baris baru, undo/redo, IME (uji headless), draf per sesi yang bertahan saat ganti sesi.
2. Completion: slash (commands.catalog + complete.slash) dan path/@ (complete.path dengan session_id) sebagai popover di caret.
3. Lampiran: tempel/drag gambar dan file seperti Electron (cari cara Electron mengirim lampiran di prompt.submit/REST upload), dengan batas ukuran yang sama.
4. Kirim lewat journal (Gateway::submit dengan input_id baru per input): tampilkan Deferred (menunggu koneksi), Uncertain/Refused (tombol coba lagi/buang eksplisit, tidak pernah otomatis), dan input dari run sebelumnya yang dimuat dari journal saat start. Interrupt (session.interrupt), steer saat turn berjalan, antre dan batalkan antrean (prompt.cancel), sesuai mode busy-input Electron.
5. Tes: unit di hermes-model; skrip --script untuk alur kirim/antre/interrupt; uji terisolasi: kirim saat koneksi putus lalu pulih (terkirim sekali, sesuai urutan ketik).
```

---

## Prompt 6: Prompt dari gateway (approval, clarify, secret, sudo)

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: semua prompt yang menunggu jawaban pengguna.
1. Approval (event approval.request → approval.respond dengan pilihan sekali/sesi/selalu/tolak seperti Electron; approval.settled menutup kartu), clarify satu pertanyaan dan batch (clarify.request/clarify.respond, clarify.lock untuk panel batch, pilihan + "Lainnya" teks bebas, multi-select), secret dan sudo (input tersembunyi, jawaban Sensitive, tidak pernah dicatat/disimpan, timeout terlihat), display.install.sudo. request.cancel dan *.settled menutup kartu di semua tempat.
2. Server request yang tidak ditangani UI tetap ditolak otomatis (Prompt 1); prompt yang datang saat sesi tidak dibuka ditandai di daftar sesi.
3. Semua bisa diselesaikan hanya dengan keyboard (D12).
4. Tes: unit model; scene fixture tiap kartu; uji terisolasi dengan mock LLM mode script ([bahaya] → approval, [tanya] → clarify), termasuk interupsi saat approval terbuka dan reconnect saat prompt terbuka (dijawab sekali).
```

---

## Prompt 7: Tombol Settings, aksesibilitas, dan golden di CI

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: penutup UI Fase 2a.
1. "Buka Settings": buka Webapp Hermes di browser sistem untuk koneksi aktif persis seperti Electron membukanya (cari di apps/desktop/electron dan src cara URL Webapp dibentuk dan diautentikasi untuk lokal, SSH, dan remote); jangan pernah menaruh tiket/token di argv yang tercatat atau di log.
2. Baseline aksesibilitas D12: semua elemen interaktif punya peran dan label AccessKit; alur inti (kirim prompt, approval, ganti sesi) bisa dengan keyboard saja; `--tree` diperiksa di tes untuk peran/label; daftar cek manual VoiceOver ditulis di log untuk dijalankan sebelum rilis.
3. Golden ±20 scene (layar di Prompt 3–6, terang dan gelap, dua ukuran termasuk lebar 360 pt) lewat `cargo xtask snap` (buat bila belum ada) dan job CI di runner macOS yang membandingkan PNG; dokumentasikan cara memperbarui golden.
```

---

## Prompt 8: Build macOS bertanda tangan dan cek update manual (D9)

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: build rilis macOS (plan D4/D9).
SEBELUM MULAI: tanyakan saya keputusan D9 (nama app, bundle id, Apple Developer ID/Team ID, lokasi feed update milik fork, mis. GitHub Releases repo ini). Jangan pernah memakai identitas, bundle id, atau feed Nous Research. Jangan meminta atau memasukkan kredensial apa pun sendiri: sertifikat dan kredensial notarisasi saya masukkan sebagai GitHub secrets; jika belum ada, berhenti dan jelaskan secret apa yang dibutuhkan.
1. Paket dmg + zip dengan cargo-packager (atau setara; batas atas versi), ikon, Info.plist, entitlements minimal, hardened runtime.
2. Tanda tangan + notarisasi + staple di CI (workflow terpisah yang hanya jalan pada tag atau workflow_dispatch), memakai secrets.
3. Cek update manual: menu "Periksa pembaruan" membaca feed fork, membandingkan versi, dan membuka halaman unduhan (tanpa auto-update di Fase 2a).
4. Verifikasi: dmg terpasang di Mac ini, Gatekeeper menerima (`spctl -a -vv`), app membuka koneksi tersimpan dan desktop.log tertulis.
```

---

## Prompt 9: Penutupan Fase 2a

```text
[tempel KONTEKS BERSAMA di sini]

TUGAS: verifikasi semua syarat "Selesai jika" Fase 2a di IMPLEMENTATION-PLAN.md satu per satu, dengan bukti:
- Saya memakai app ini setiap hari untuk chat dengan Hermes di VPS tanpa membuka app Electron: siapkan daftar cek dogfooding (alur harian, apa yang dicatat), minta saya menjalankannya selama beberapa hari, lalu kumpulkan temuan dari desktop.log dan catatan saya. Perbaiki yang menghalangi.
- Koneksi putus (laptop tidur, jaringan berganti) pulih sendiri tanpa kehilangan pesan: uji terisolasi otomatis (putus socket, sleep tersimulasi lewat jam) dan uji nyata lewat SSH ke VPS (dengan izin saya), termasuk mengirim saat terputus.
- Golden ±20 scene lolos di CI (runner macOS).
- Build macOS terpasang dari dmg (Prompt 8).
Untuk syarat yang belum terpenuhi, kerjakan atau laporkan dengan jelas apa yang kurang. Setelah semuanya hijau, minta review akhir Fable 5.2 high untuk seluruh Fase 2a, perbaiki, update plan (tandai Fase 2a selesai), commit, push, tunggu CI hijau, lalu ringkas apa yang siap untuk Fase 2b dan susun FASE2B-PROMPTS.md dengan format yang sama.
```
