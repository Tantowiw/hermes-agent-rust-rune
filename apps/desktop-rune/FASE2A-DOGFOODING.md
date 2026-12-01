# Dogfooding Fase 2a: pakai Hermes Rune setiap hari

Syarat penutup Fase 2a yang tidak bisa dibuktikan oleh tes: **Anda memakai app ini setiap hari untuk chat
dengan Hermes di VPS tanpa membuka app Electron.** Dokumen ini daftar cek untuk beberapa hari itu dan apa yang
dicatat, supaya temuannya bisa diperbaiki.

## Menjalankan

Dari checkout ini (build rilis, lebih cepat dari debug):

```bash
cd apps/desktop-rune
cargo run --release -p hermes-desktop
```

Atau paket `.app`/`.dmg` (belum bertanda tangan Developer ID, jadi hanya jalan di Mac yang membangunnya):

```bash
cd apps/desktop-rune
cargo xtask package-macos
open "target/package/Hermes Rune.app"
```

Koneksi VPS dipilih dari pemilih di kiri atas (koneksi tersimpan di app Electron/Webapp muncul di sana; app
ini belum punya layar tambah/edit koneksi, itu Fase 2b). `desktop.log` ada di `~/.hermes/logs/desktop.log`.

## Alur harian (centang yang sempat dicoba)

- [ ] Buka app: koneksi terakhir terbuka sendiri; statusnya jelas (menemukan, menghubungkan, terhubung).
- [ ] Daftar sesi: judul dan urutan masuk akal; "Load more" bekerja; sesi yang berjalan bertanda.
- [ ] Buka sesi lama: transcript lengkap, blok kode, tool pill bisa dibuka, penalaran terlipat.
- [ ] Kirim pesan baru; balasan mengalir tanpa patah-patah; scroll tetap di bawah saat mengikuti.
- [ ] Kirim saat balasan berjalan (mode bawaan: *redirect*); coba juga ⌘Enter (antre), tombol Steer, dan Stop/Esc.
- [ ] Antrean: batalkan satu prompt yang antre; "Steer now" bila ada.
- [ ] Ketik `/` di awal dan `@` di tengah pesan: popover muncul; Tab/Enter memilih; folder bisa dimasuki.
- [ ] Tempel gambar dan seret satu berkas ke composer; kirim; gateway menerimanya.
- [ ] Approval perintah: Run, Allow this session, Always allow… (minta konfirmasi), Reject.
- [ ] Pertanyaan (clarify): pilih satu, banyak, ketik jawaban lain, Skip.
- [ ] Permintaan password/secret: masuk ke kolom tersembunyi; Cancel/Esc membalas kosong.
- [ ] Ganti judul sesi, arsipkan sesi, ganti model (termasuk model mahal yang minta konfirmasi).
- [ ] Tombol **Settings** membuka Webapp di browser (hanya untuk gateway lokal dan URL; SSH belum).
- [ ] **Check for updates** menjawab (feed belum punya rilis `desktop-rune-v…`: "no release has been published yet" itu normal).
- [ ] Tutup laptop 10+ menit lalu buka: app pulih sendiri, tidak ada pesan hilang atau ganda.
- [ ] Ganti jaringan (Wi-Fi ke hotspot): pulih sendiri.
- [ ] Kirim pesan saat koneksi mati: "Waiting for the connection", terkirim sekali setelah pulih.
- [ ] Jendela sempit (< 720 pt): daftar dan sesi bergantian, semua tombol terjangkau.
- [ ] Hanya keyboard: Tab dari composer kosong ke kartu approval/pertanyaan; Enter menekan tombol terfokus.

## Yang dicatat (satu baris per kejadian)

| Waktu | Apa yang dilakukan | Apa yang terjadi | Seharusnya | Menghalangi? |
|---|---|---|---|---|

Tandai **menghalangi** bila Anda terpaksa membuka app Electron untuk menyelesaikan pekerjaan. Itu yang
diperbaiki lebih dulu. Sertakan juga: kapan app terasa lambat atau patah-patah, teks yang terpotong, tombol
yang tidak bisa dijangkau, dan pesan yang hilang atau terkirim dua kali (yang terakhir paling serius).

## Mengumpulkan log

```bash
tail -n 200 ~/.hermes/logs/desktop.log
```

`desktop.log` tidak memuat tiket, token, isi pesan, atau jawaban password/secret (ada tes yang menjaganya),
tetapi baca sebelum membagikannya. Bila ada crash, panic hook menulis lokasinya ke log yang sama.

## Setelah beberapa hari

Berikan catatannya. Temuan yang menghalangi diperbaiki dulu; setelah itu Fase 2a bisa ditutup (daftar "Selesai
jika" di IMPLEMENTATION-PLAN.md) dan Fase 2b dimulai.
