# Prompt Fase 3: Bot Mode inti (untuk Claude Code)

Fase 3 **dimajukan di depan sisa Fase 2b** (keputusan pengguna, 2026-12-01): pengguna memakai Hermes terutama
lewat Bot Mode, jadi app baru berguna baginya setelah roster, Bot Chat, dialog bot, avatar, dan routines ada.
Urutan lengkap dan apa yang ditunda ada di "Urutan baru" di `FASE2B-PROMPTS.md`.

Jalankan berurutan, **satu prompt per sesi**. Tiap prompt dimulai dengan **konteks bersama Fase 2b**
(`FASE2B-PROMPTS.md`, bagian "Konteks bersama", ditempel apa adanya) lalu **konteks tambahan Fase 3** di bawah
ini, lalu tugasnya. Yang harus sudah selesai sebelum F3-1: Prompt 3 (navigasi, kit formulir, kelola koneksi),
Prompt 5 (model/provider/profile) dan Prompt 9 (slash command sebagai command, `commands.catalog`) dan bagian
kompres dari Prompt 8 (`session.mutate`), semuanya dengan CI hijau.

Tujuan (IMPLEMENTATION-PLAN.md, "### Fase 3"): **alur `website/docs/user-guide/bot-mode.md` sampai bagian Routines
berjalan di app Rune, termasuk bot di koneksi kedua (mis. VPS).** Bukan Fase 3: group chat dan bot-to-bot (Fase 5),
Bot Screen (Fase 4), voice (Fase 6), pet gallery selain thumbnail (belum dijadwalkan).

Fokus platform: **macOS dulu** (aturan di konteks bersama Fase 2b); app hanya diverifikasi di macOS dan Ubuntu, Windows kembali di Fase 7.

Pengguna tidak memakai Hermes Cloud. Uji ke VPS hanya dengan izin per perintah dan hanya di direktori uji
(aturan di konteks bersama).

---

## Konteks tambahan Fase 3 (tempel setelah konteks bersama di setiap prompt)

```text
KONTEKS BOT MODE
- Bot adalah profil Hermes: tidak ada primitif baru. Roster = `profiles.list` (server: tui_gateway/methods_profiles.py; baris membawa last_session, worker_session, canonical_session dan metadata `ui_meta`/BotMeta), `profiles.describe`, `profiles.configure` (tulis BotMeta dengan CAS), `profiles.create`, `profiles.set_asset`/`profiles.get_asset` (avatar), `cron.manage` (routines; tui_gateway/methods_tools.py), `image.generate` (potret AI). Cek ketersediaan per method (`runtime.describe`, -32601) dan sembunyikan fiturnya dengan penjelasan bila tidak dilayani (§2.2.9).
- Referensi perilaku (Electron/React; jangan diubah): apps/desktop/src/plugins/hermes-bots/ (data.ts 1774 baris: roster, BotMeta, CAS; canonical-chat.ts: Bot Chat; routing.ts: ProfileRoute dan pintu RPC per koneksi; roster-pane-derivation.ts, roster-sections.tsx, bot-row.tsx, create-dialog.tsx, edit-profile-dialog.tsx, avatar*.tsx, cron.tsx), apps/desktop/electron/connection-registry.ts (`buildAgentRoster`, sekitar baris 782-866: gabungan profil semua koneksi, handle `@nama-device` bila nama kembar), dan dokumen perilaku website/docs/user-guide/bot-mode.md (bagian "The Bots pane" sampai "Routines").
- Aturan yang sudah dipastikan oleh dokumen itu dan harus dipenuhi: satu Bot Chat kanonik per bot, dibuat dan di-pin saat bot lahir; klik baris selalu membuka Bot Chat itu; `/new` dan `/reset` di dalamnya diarahkan ke `/compact`; mengarsipkan Bot Chat memensiunkannya (klik berikutnya membuat yang baru) dan sapuan arsip otomatis tidak pernah memensiunkannya; "Hide Bot" hanya tampilan dan tersimpan di metadata profil; bagian (section) tersimpan per bot (id dan nama) di `ui_meta`, daftar bagian per desktop; routine adalah cron job bernama `[bot:<nama>] <routine>`.
- Bot di koneksi lain dijangkau lewat rute `(connectionId, profile)`; jendela tidak pernah berpindah gateway. Tiap rute punya leasenya sendiri (satu socket per rute) dan jawaban dari rute lain tidak boleh tercampur (identitas koneksi dan profil ikut di setiap event dan command, counter generasi menolak jawaban basi).
- Data bot tinggal di backend (profil), bukan di app: app hanya menulis lewat RPC dengan CAS dan tidak menyimpan salinan yang bisa berbeda. Yang boleh disimpan lokal hanya preferensi tampilan per desktop (urutan section, daftar section kosong) di ui-preferences dengan kunci `hermes.desktop.rune.*`.
- Uji terisolasi: spikes/gate dengan HERMES_HOME sementara dan profil uji dibuat di dalamnya; bot di koneksi kedua diuji dengan gateway terisolasi kedua (remote_isolation.rs untuk host jauh, hanya dengan izin saya). Jangan membuat atau mengubah profil di ~/.hermes atau di VPS produksi.
```

---

## F3-1: Roster bot

```text
[tempel KONTEKS BERSAMA lalu KONTEKS BOT MODE di sini]

TUGAS: tab "Bots" di sidebar dan roster-nya, hanya baca dulu (belum ada dialog tulis).
1. Model (hermes-model, tanpa IO): `Route`/tab Sessions | Bots; `Roster` dari `profiles.list` semua koneksi (gabungan dengan aturan `buildAgentRoster`: satu baris per (koneksi, profil), handle `@nama-device` bila nama kembar, urutan, `default` dulu); pembaruan berkala dan saat `profiles.changed`/event terkait bila ada; jawaban basi dari koneksi yang sudah berganti atau dihapus diabaikan; satu koneksi gagal tidak mengosongkan yang lain (baris itu ditandai "tidak terjangkau").
2. Tampilan roster: baris dengan avatar sementara (inisial, belum blobatar), nama, pratinjau pesan terakhir dan waktu (dari `canonical_session`/`last_session`), penanda belum dibaca, penanda koneksi bila lebih dari satu. Pencarian (ketik langsung menyaring), filter "Active now" (pemilik giliran hidup yang difokus, bot yang menulis dalam 90 detik terakhir, heartbeat worker baru; koneksi terhubung saja BUKAN berarti bekerja), hide/unhide bot (BotMeta lewat `profiles.configure` dengan CAS, ikon mata dengan titik bila ada aktivitas tersembunyi; bot tersembunyi tidak memunculkan toast), sections buatan pengguna (buat/ganti nama/urutkan/hapus dengan Undo, pindahkan bot lewat menu dan seret-lepas dengan Esc membatalkan; keanggotaan di `ui_meta` bot, daftar section di preferensi per desktop; bersarang di bucket koneksi bila lebih dari satu).
3. Lebar sempit: daftar dan Bot Chat bergantian seperti chat; semua bisa dengan keyboard (daftar, hide, section, seret punya padanan keyboard).
4. Tes: model (gabungan multi-koneksi, @handle kembar, jawaban basi, satu koneksi gagal, filter Active now dengan jam yang disuntik), scene dan golden (kosong, banyak bot, dua koneksi, bot tersembunyi, section, sempit), a11y semua scene, tes tulis BotMeta dengan CAS (konflik: dibaca ulang, tidak menimpa), uji terisolasi: buat dua profil uji di gateway terisolasi lalu lihat roster, hide satu, buat section, tutup dan buka lagi app (state dari backend), dan kedua desktop (dua App) melihat hide yang sama.
```

---

## F3-2: Bot Chat kanonik

```text
[tempel KONTEKS BERSAMA lalu KONTEKS BOT MODE di sini]

TUGAS: percakapan permanen tiap bot.
1. Membuka bot: klik baris membuka Bot Chat kanoniknya (dari `canonical_session`; bila belum ada, dibuat lewat jalur yang sama dengan canonical-chat.ts dan di-pin; pembuatan idempoten: dua klik cepat atau dua desktop tidak membuat dua), judul tab diberi nama bot, tab lain milik bot tetap terbuka di sampingnya. Klik kanan: "Open recent session" membuka sesi biasa terbaru bot sebagai tab di samping Bot Chat; baris tidak berubah.
2. Composer Bot Chat: `/new` dan `/reset` diarahkan ke `/compact` (memakai kompres dari Prompt 8 dan slash command sebagai command dari Prompt 9); sesi biasa tetap bebas `/new`. Memilih model dari composer Bot Chat menempel ke chat itu sampai profil bot mengubah modelnya (aturan di dokumen).
3. Arsip: mengarsipkan Bot Chat memensiunkannya (klik berikutnya membuat yang baru; yang lama tetap tersembunyi, tidak terjangkau dari bot maupun tampilan arsip); sapuan arsip otomatis tidak pernah memensiunkan. Pastikan app tidak pernah mengarsipkan Bot Chat lewat jalur lain (mis. "arsipkan semua").
4. Pesan pembuka: bot baru memperkenalkan diri sebagai pesan pertama Bot Chat (alur create di F3-3 memicunya; di sini hanya tampilannya).
5. Rute: bot di koneksi lain dibuka lewat rutenya; sesi, composer, kartu approval/clarify, journal kirim-saat-putus semuanya berjalan lewat rute itu dan tidak tercampur dengan bot lain atau koneksi aktif.
6. Tes: model (idempotensi pembuatan, `/new` jadi `/compact` hanya di Bot Chat, pensiun dan penggantian, rute dua koneksi dengan bot kembar nama), scene/golden (Bot Chat, tab bernama, pensiun), uji terisolasi (klik bot membuat Bot Chat sekali, dua App membuka bot yang sama dan hanya satu sesi kanonik; `/new` memadatkan tanpa membuat sesi baru; arsip lalu klik membuat penggantinya), dan uji bot di gateway kedua terisolasi.
```

---

## F3-3: Dialog bot

```text
[tempel KONTEKS BERSAMA lalu KONTEKS BOT MODE di sini]

TUGAS: membuat, mengubah, menggandakan, dan menghapus bot.
1. New Agent: jalur cepat (Name, Title, Description) dan Advanced (clone dari profil lain atau Fresh profile, create empty, pin model/provider memakai pemilih dari Prompt 5, SOUL.md kustom, enablement skill/toolset/MCP per bot dengan katalog hidup dari server, "copy API keys dari profil utama" aktif bawaan dengan keterangan OAuth tunggal-pakai tidak disalin). Peringatan pembuatan tetap terlihat setelah dialog menutup (dapat ditutup satu per satu atau Clear all; tombol "Configure model" bila model belum diatur). Bila lebih dari satu koneksi: pemilih "Create on" membuat profil di backend koneksi itu tanpa berpindah gateway; sumber clone adalah profil milik koneksi target; membatalkan dialog membuang draf profil di mesin tempat ia dibuat.
2. Edit Profile (avatar dan tampilan menyusul di F3-4: di sini title, description, model pin, skill/toolset/MCP, SOUL.md penuh), Duplicate (clone penuh), Delete (konfirmasi destruktif seperti menu profil; `default` tidak bisa dihapus).
3. Penulisan BotMeta/CAS lewat `profiles.configure`; konflik menampilkan apa yang berubah dan menawarkan muat ulang, tidak pernah menimpa diam-diam. Semua gagal di tengah (profil terbuat tetapi konfigurasi gagal) meninggalkan keadaan yang jelas dan bisa diulang atau dibersihkan, tidak profil yatim tanpa penjelasan.
4. Dialog memakai kit formulir (Prompt 3) dan i18n (katalog, tanpa literal di view); tutup dengan Esc hanya bila tidak ada IME yang sedang menyusun.
5. Tes: model (alur form, validasi per kolom, nama kembar, gagal di tengah, konflik CAS), scene/golden (cepat, Advanced, Create on, peringatan, hapus), a11y dan keyboard-only, dan uji terisolasi: membuat bot di gateway terisolasi (Fresh dan clone), mengubahnya, menggandakannya, menghapusnya, melihat Bot bermunculan di roster dan Bot Chat pertama memuat pesan perkenalan; bot di gateway terisolasi kedua lewat "Create on"; tidak ada profil tersisa di ~/.hermes.
```

---

## F3-4: Avatar

```text
[tempel KONTEKS BERSAMA lalu KONTEKS BOT MODE di sini]

TUGAS: wajah tiap bot.
1. Port blobatar 2.7.0 (MIT; ambil lisensinya apa adanya ke crate/berkas yang memuatnya dan catat di NOTICE): wajah blob deterministik dari nama (nama sama, wajah sama), randomize, lock face, enam siluet; wajah geometris klasik 7 bentuk × 10 warna; sigil; pose animasi saat giliran hidup yang difokus (condong, melihat ke atas, tiga titik; kembali idle saat selesai; kepemilikan memuat koneksi sehingga bot kembar nama di gateway lain tidak meminjam pose); animasi kerja bagi worker latar. Digambar sebagai bentuk Rune (bukan glyph/font; deterministik agar golden stabil) dan portabel (tanpa dependensi platform).
2. Gambar unggahan (pemilih berkas native, validasi tipe dan ukuran, thumbnail dengan backfill PNG 160 px; disimpan lewat `profiles.set_asset`, dibaca lewat `profiles.get_asset` dengan cache dan jawaban basi ditolak) dan potret AI lewat `image.generate` bila backend gambar terkonfigurasi (jalan di gateway lokal dan jauh; jika tidak tersedia, tombolnya disembunyikan dengan penjelasan). Thumbnail pet hanya sebagai gambar statis dari aset yang sudah ada (tanpa galeri petdex).
3. Pemilih avatar di dialog New Agent dan Edit Profile (F3-3): wajah mengikuti nama yang diketik langsung; tersimpan di metadata profil sehingga tampil sama di semua desktop.
4. Tes: determinisme (nama sama, hash/gambar sama; nama beda, beda), pose dan kepemilikan koneksi, scene/golden (semua gaya, pose, unggahan, potret AI gagal/berhasil), a11y (teks alternatif nama bot), dan uji terisolasi (unggah gambar, baca ulang dari dua App, `image.generate` terhadap LLM/gambar tiruan atau "tidak tersedia").
```

---

## F3-5: Routines dan routing per bot

```text
[tempel KONTEKS BERSAMA lalu KONTEKS BOT MODE di sini]

TUGAS: jadwal per bot dan penutupan rute.
1. Panel Routines di samping chat hanya saat tab Bots aktif (hilang saat kembali ke Sessions; ✕ menyembunyikannya sampai keluar-masuk tab, kembali sebagai tab tepi kanan terlipat). Routine adalah cron job `[bot:<nama>] <routine>` lewat `cron.manage` (daftar, buat, ubah, jeda/lanjut, jalankan sekarang, hapus), pemilih jadwal terstruktur (frekuensi dulu, lalu hanya detail yang relevan) dan field Advanced untuk string jadwal mentah; hasil proses muncul di riwayat Bot Chat bot itu. Halaman Cron umum (semua job, bukan hanya bot) di Settings memakai API yang sama.
2. Routing per bot (`ProfileRoute`) dan lease socket per rute: satu koneksi per rute, dibuka malas dan ditutup bila tidak dipakai atau koneksinya dihapus/diubah; semua panggilan bot (sesi, cron, profiles, avatar) lewat pintu rute pemiliknya; bila koneksi pemilik dihapus, bot menjadi "tidak terjangkau" dengan penjelasan, tidak jatuh ke gateway lain.
3. Pengecekan ketersediaan per fitur untuk semua method older handler (§2.2.9): tiap fitur Bot Mode memeriksa `runtime.describe`/-32601 per rute dan menampilkan penjelasan yang jelas bila gateway lama tidak mendukungnya.
4. Tes: model (rute, lease, penghapusan koneksi, fitur tidak tersedia), scene/golden (panel, jadwal, kosong, tidak tersedia), uji terisolasi (buat routine, lihat di `hermes cron list` terisolasi, jalankan sekarang, hasil di Bot Chat; dua gateway terisolasi dengan bot kembar nama tidak saling tercampur).
```

---

## F3-6: Penutupan Fase 3

```text
[tempel KONTEKS BERSAMA lalu KONTEKS BOT MODE di sini]

TUGAS: verifikasi "Selesai jika" Fase 3 satu per satu dengan bukti: alur `bot-mode.md` sampai bagian Routines berjalan di app Rune, termasuk bot di koneksi kedua.
1. Jalankan semua uji terisolasi Fase 3 dan `f2-bridge` (flaky pada start pertama home baru: ulangi dan laporkan); pastikan tidak ada yang tersisa di ~/.hermes.
2. Dengan izin saya per perintah, ujikan terhadap VPS (hanya di ~/hermes-rune-test-<pid> lewat remote_isolation.rs): roster dengan bot di VPS, Bot Chat lewat SSH, kirim-saat-terputus lewat SSH dari app Rune sendiri, tidur laptop dan ganti jaringan; potret baca-saja VPS sebelum dan sesudah.
3. Buku paritas: perbarui `PARITY.md`/`contract/parity-map.txt` (hermes-bots/canonical, profiles, cron) dan `cargo xtask parity-ledger --check`.
4. Tulis daftar dogfooding Bot Mode (`FASE3-DOGFOODING.md`, gaya FASE2A-DOGFOODING.md): roster, Bot Chat harian, routine, bot di VPS, tidur/ganti jaringan; pengguna menjalankannya (syarat penutup yang tidak terbukti tes).
5. Tulis `FASE4-PROMPTS.md` (Bot Screen) dari bagian "### Fase 4" di IMPLEMENTATION-PLAN.md, mengikuti gaya file ini, dan perbarui log kemajuan Fase 3 serta jadwal.
6. Review akhir Fable 5.2 high atas seluruh Fase 3 (bukan hanya diff terakhir) dengan probe dan mutasi pada aturan Bot Chat dan rute.
```
