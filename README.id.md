<div align="center">

<img src="crates/nousort/assets/icon/logo.png" alt="nousort" width="96">

# nousort

**Perapi file otomatis untuk Windows, ditulis dengan Rust.**

nousort memantau folder tempat file biasa menumpuk, seperti Downloads, Desktop, dan
folder screenshot, lalu memindahkan setiap file baru ke tempatnya. File tidak pernah
ditimpa, dan setiap tindakan bisa diurungkan.

[![CI](https://github.com/BBguss/nousort/actions/workflows/ci.yml/badge.svg)](https://github.com/BBguss/nousort/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/BBguss/nousort?sort=semver)](https://github.com/BBguss/nousort/releases)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue)](#lisensi)
[![Platform: Windows 10 | 11](https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-0078D6)](#kebutuhan-sistem)
[![Rust](https://img.shields.io/badge/rust-stable-orange?logo=rust)](https://www.rust-lang.org)

[English](README.md) · Bahasa Indonesia

</div>

## Fitur

- **Merapikan file baru sesuai aturan.** Aturan diperiksa dari atas ke bawah; aturan pertama yang cocok menentukan tujuannya. Sudah ada sebelas aturan bawaan (gambar, video, musik, PDF, file Office, teks, kunci, installer, arsip).
- **Otomatis atau Manual, per folder.** Folder Otomatis memindah file begitu selesai masuk. Folder Manual mengumpulkannya di **Tinjau** sampai Anda setujui.
- **Penanganan duplikat.** File baru yang identik byte demi byte dengan file yang sudah ada di tujuannya dihapus, bukan dipindah. Pemindaian seluruh drive mencari grup duplikat di drive Anda dan membiarkan Anda memilih salinan mana yang dibuang.
- **Urungkan.** Setiap batch adalah satu sesi di jurnal. **Urungkan sesi terakhir** mengembalikan file, dan bisa diulang untuk mundur ke sesi-sesi sebelumnya.
- **Lihat dulu sebelum memindah.** Halaman aturan menunjukkan file mana yang akan terkena sebuah aturan sebelum Anda menyimpannya, dan **Pratinjau semua aturan** (atau `nousortctl preview`) menampilkan apa yang akan dilakukan semua aturan pada file di folder yang dipantau, tanpa menyentuhnya.
- **Riwayat.** Setiap pemindahan, salinan, dan penghapusan, per hari dan per sesi, dengan pencarian. Satu file atau satu sesi bisa dikembalikan.
- **Pembersihan jika diminta.** Menampilkan installer dan arsip lama, file terbesar, dan folder kosong. Yang Anda pilih dan konfirmasi dipindah ke Recycle Bin.
- **Tray dan CLI.** Jeda, rapikan, dan urungkan dari ikon tray, atau otomatisasi lewat `nousortctl`.
- **Bahasa Inggris dan Indonesia.** Mengikuti bahasa tampilan Windows, atau pilih di Pengaturan.
- **Kecil dan native.** Dua file exe Rust, tanpa installer, tanpa service.

## Jaminan keamanan

nousort memindahkan file Anda, jadi aturan ini didahulukan:

- **Tidak ada yang ditimpa.** Nama yang sudah ada di tujuan diberi akhiran ` (2)`, ` (3)`…, atau file dilewati jika aturannya begitu.
- **Duplikat dipastikan dengan hash penuh.** Ukuran yang sama hanya petunjuk. Salinan baru dihapus setelah seluruh isi kedua file di-hash (BLAKE3) dan terbukti identik, lalu diperiksa sekali lagi tepat sebelum dihapus. Nama mirip dengan isi berbeda tidak pernah dianggap duplikat. Hard link ke file yang sama juga bukan duplikat.
- **Recycle Bin adalah bawaan.** File yang dihapus masuk ke Recycle Bin. Hapus permanen harus dipilih sendiri di Pengaturan, selalu meminta konfirmasi, dan tidak pernah terjadi di latar belakang: di mode Otomatis, duplikat dikirim ke Tinjau. Jika file tidak bisa masuk Recycle Bin (drive tanpa Recycle Bin, jalur terlalu panjang, file terlalu besar), file tidak dihapus: duplikat yang baru tiba dikirim ke Tinjau, dan salinan hasil pindai dilewati.
- **Bisa diurungkan.** File yang dipindah dikembalikan, dan file di Recycle Bin dipulihkan. Hapus permanen tidak bisa diurungkan dan ditandai demikian.
- **File yang sedang dipakai dibiarkan.** File baru dipindah setelah ukuran dan waktu tulisnya tidak berubah selama waktu tunggu stabil (bawaan 10 detik) dan, selama **Lewati file yang terbuka** aktif (bawaan), hanya jika file bisa dibuka secara eksklusif. File yang masih diunduh (`.crdownload`, `.part`, `.tmp`, `.download`) dilewati secara bawaan (daftarnya bisa diubah di Pengaturan).
- **Pemindahan antar-drive tidak meninggalkan file setengah jadi.** Pemindahan ke drive lain menyalin dulu ke `<nama>.nousort-partial`, memastikan salinan itu utuh dan sudah tertulis di disk, memberinya nama akhir, lalu menghapus file asli. Jika file asli tidak bisa dihapus, salinannya ditarik kembali dan pemindahan dilaporkan gagal. File `.nousort-partial` sisa crash tidak pernah dirapikan dan dilaporkan saat mulai; hapus sendiri.
- **Folder proyek dan sistem tidak pernah disentuh.** Semua yang ada di dalam folder berisi `.git`, `package.json`, `Cargo.toml`, `*.sln`, dan penanda sejenis dilewati. Begitu juga file tersembunyi dan file sistem, pintasan (`.lnk`), `desktop.ini`, folder berawalan titik, file placeholder cloud (online-only), serta folder `AppData`, `Windows`, `Windows.old`, `Program Files`, `Program Files (x86)`, `ProgramData`, `$Recycle.Bin`, dan `System Volume Information`.
- **Tidak ada seluruh drive, folder sistem, atau folder proyek.** Root drive (`C:\`), folder pengguna Anda sendiri (`C:\Users\anda`) atau folder di atasnya, folder di dalam Windows, `Program Files`, `ProgramData`, atau `AppData`, dan folder proyek (selama **Lewati folder proyek** aktif) tidak bisa ditambahkan sebagai folder dipantau; Pengaturan menjelaskan alasannya. Folder seperti itu dari versi lama tetap dipantau, dengan catatan di Beranda.
- **Penghapusan duplikat hanya untuk yang Anda centang.** Di hasil pindai, grup awalnya tidak dicentang. **Hapus** hanya menyentuh grup yang Anda centang di antara yang tampil, dan meminta konfirmasi dengan jumlah grup, file, dan byte lebih dulu.
- **File lama tidak pernah dipindah diam-diam.** Saat Anda mulai memantau sebuah folder, file yang sudah ada di dalamnya masuk ke Tinjau, apa pun modenya. Hanya file yang datang sesudahnya yang mengikuti mode Otomatis atau Manual.

## Kebutuhan sistem

- Windows 10 atau 11, 64-bit
- **WebView2 runtime** untuk jendela pengaturan. Sudah ada di Windows 11, dan di Windows 10 terpasang bersama Edge.

## Instalasi

1. Unduh `nousort-<versi>-windows-x64.zip` dari [Rilis](https://github.com/BBguss/nousort/releases) dan ekstrak ke folder Anda sendiri, misalnya `C:\nousort\`.
2. Jalankan `nousort.exe`. Ikon tray muncul.
3. Klik ikon tray untuk membuka jendela pengaturan.

> Rilis belum ditandatangani (code signing), jadi SmartScreen bisa memberi
> peringatan saat pertama kali dijalankan. Pilih **More info › Run anyway**,
> atau build sendiri dari source.

### Pertama kali dijalankan

Saat pertama kali dijalankan, nousort menulis konfigurasi bawaan:

- **Folder dipantau:** **Downloads** (Otomatis) dan **Desktop** (Manual). Keduanya dicari lewat ID known folder Windows, jadi folder yang dialihkan atau ada di OneDrive tetap berfungsi.
- **Aturan:** sebelas aturan bawaan di bawah.
- **Mulai bersama Windows** aktif secara bawaan, jadi nousort menambahkan dirinya ke `HKCU\…\Run`. Matikan di **Pengaturan › Aplikasi** jika Anda lebih suka menjalankannya sendiri.

File yang sudah ada di Downloads dan Desktop tidak dipindah. File itu menunggu di **Tinjau** sampai Anda memprosesnya.

### Delapan bagian

| Bagian | Fungsinya |
|---|---|
| **Beranda** | Ringkasan hari ini (dipindah, duplikat dihapus, menunggu ditinjau, dilewati), statistik 12 minggu terakhir, aktivitas terbaru, aksi cepat (**Rapikan sekarang**, **Pindai duplikat**, **Urungkan sesi terakhir**), **Rapikan file ini sekali** untuk file yang Anda jatuhkan ke jendela atau pilih, folder yang dipantau, dan tombol Jeda. |
| **Folder dipantau** | Tambah atau hapus folder, pilih Otomatis atau Manual untuk masing-masing, dan tentukan apakah subfolder ikut. Folder Screenshots dan Captures ditawarkan sebagai saran sekali klik jika ada. |
| **Aturan** | Tabel aturan berurutan. Seret baris (atau tekan Alt+Atas / Alt+Bawah) untuk mengurutkan, klik baris untuk mengubahnya di halaman tersendiri, uji nama file, pratinjau semua aturan pada file Anda, serta impor atau ekspor aturan sebagai JSON. **Preset** menambahkan aturan siap pakai dalam keadaan mati, dan membuat aturan dari file yang Anda pilih. |
| **Tinjau** | File yang menunggu persetujuan Anda, sebagai daftar atau gambar, beserta tujuannya. Ubah tujuan satu atau beberapa file, simpan duplikat, lalu **Proses N file** atau **Lewati semua**. |
| **Riwayat** | Apa yang dilakukan nousort, per hari dan per sesi, dengan pencarian, filter, dan periode. Kembalikan satu file atau satu sesi. |
| **Duplikat** | Pemindaian duplikat seluruh drive dan hasilnya. |
| **Pembersihan** | Installer dan arsip lama (bawaannya mati), file terbesar, dan folder kosong. Tidak ada yang dicentang otomatis, dan yang Anda hapus dipindah ke Recycle Bin. |
| **Pengaturan** | Cara menghapus file, kapan merapikan (jam, jam tenang, baterai, layar penuh; semua bawaannya mati), waktu dan keamanan, perilaku duplikat, dan aplikasi (mulai bersama Windows, entri Explorer, notifikasi, bahasa, warna gelap atau terang, log). |

## Folder dipantau

Setiap folder yang dipantau punya mode:

- **Otomatis** memindah file baru begitu stabil. Pengecualiannya file kunci (`.pem`, `.key`, `.pfx`, `.p12`, `.ovpn`): selalu masuk ke Tinjau.
- **Manual** memasukkan file baru ke Tinjau beserta usulan tujuannya. Tidak ada yang dipindah sampai Anda mengklik **Proses**.

**Subfolder** mati secara bawaan, jadi subfolder milik Anda dibiarkan kecuali Anda mengaktifkannya. Jika diaktifkan belakangan, file yang sudah ada di subfolder diperlakukan seperti file lama: masuk ke Tinjau. Folder dipantau di dalam folder dipantau lain tetap memakai modenya sendiri. File yang sudah berada di tujuan aturannya dibiarkan di tempatnya. Folder tujuan aturan tidak pernah dipantau, bahkan jika berada di dalam folder yang dipantau (misalnya `Downloads\Installers`), sehingga file yang sudah rapi tidak dirapikan lagi.

**Rapikan sekarang** memindai ulang semua folder yang dipantau, bahkan saat dijeda. Folder Otomatis memindah filenya; folder Manual hanya mengisi Tinjau, dan bagian Tinjau terbuka jika ada yang menunggu.

Perubahan ditangkap dengan `ReadDirectoryChangesW`. Pemindaian ulang berjalan saat mulai dan setiap kali watcher kelebihan event, jadi file yang datang saat nousort tidak berjalan tetap ditangani.

## Aturan

Sebuah aturan berisi:

- **Kategori atau ekstensi:** salah satu kategori bawaan dan/atau ekstensi tambahan seperti `heic raw`.
- **Pola nama (opsional):** glob dengan `*` dan `?`, dipisah `|`, tanpa membedakan huruf besar-kecil. Contoh: `screenshot*|screen shot*`.
- **Ekspresi reguler (opsional):** dicari di mana saja dalam nama, tanpa membedakan huruf besar-kecil. Jika pola nama juga diisi, keduanya harus cocok.
- **Ukuran (opsional):** lebih kecil atau lebih besar dari sekian MB.
- **Umur (opsional):** dibuat atau terakhir diubah lebih atau kurang dari sekian hari yang lalu. File dilihat lagi sekali sehari.
- **Diunduh dari (opsional):** situs seperti `github.com`, termasuk subdomainnya. Windows menyimpannya pada kebanyakan unduhan; nousort hanya memakai nama situsnya, tidak pernah alamat lengkapnya.
- **Folder dipantau (opsional):** aturan hanya berlaku untuk file di folder ini.
- **Folder tujuan**, atau **biarkan di tempat**.
- **Pindahkan atau salin.** File yang disalin tetap di tempatnya dan disalin sekali untuk tiap versinya.
- **Nama baru (opsional):** templat dengan placeholder di bawah dan `{name}`, misalnya `{yyyy}-{MM}-{dd} {name}`. Ekstensinya selalu tetap.
- **Jika nama sudah ada:** tambah nomor ` (2)` (bawaan) atau lewati file.

Aturan aktif pertama yang cocok yang dipakai. **Uji aturan** menunjukkan aturan mana yang cocok untuk sebuah nama file dan ke mana file itu akan dipindah.

### Aturan bawaan

| # | Jika | Pindah ke |
|---|---|---|
| 1 | nama `screenshot*` atau `screen shot*`, gambar | `{Pictures}\Screenshots\{yyyy-MM}` |
| 2 | Gambar: jpg jpeg png gif webp heic heif bmp tif tiff avif svg | `{Pictures}` |
| 3 | Video: mp4 mkv mov avi webm wmv flv 3gp m4v | `{Videos}` |
| 4 | Audio: mp3 m4a wav flac ogg opus aac wma | `{Music}` |
| 5 | pdf | `{Documents}\PDF` |
| 6 | doc docx xls xlsx ppt pptx odt ods odp rtf | `{Documents}\Office` |
| 7 | txt md csv json xml log | `{Documents}\Text` |
| 8 | Kunci: pem key pfx p12 ovpn | `{Documents}\Keys` |
| 9 | exe msi msix appx apk | `{Downloads}\Installers` |
| 10 | zip rar 7z tar gz tgz xz | `{Downloads}\Archives` |
| 11 | lainnya | biarkan di tempat |

### Placeholder

Folder tujuan bisa memakai placeholder berikut:

| Placeholder | Artinya |
|---|---|
| `{Downloads}` `{Desktop}` `{Documents}` `{Pictures}` `{Videos}` `{Music}` | Known folder Windows tersebut, di mana pun lokasi sebenarnya (termasuk folder yang dialihkan atau di OneDrive). Harus berada di awal jalur. |
| `{Profile}` | Folder profil pengguna Anda, `%USERPROFILE%`. |
| `{yyyy-MM}` | Tahun dan bulan dari waktu terakhir file ditulis (waktu setempat), misalnya `2026-11`. Boleh muncul di mana saja setelah bagian pertama. |
| `{yyyy}` `{MM}` `{dd}` | Bagian-bagian tanggal itu secara terpisah. |
| `{taken:yyyy-MM}`, `{taken:yyyy}`, `{taken:MM}`, `{taken:dd}` | Kapan foto diambil: tanggal di dalam foto, atau tanggal di nama file, atau waktu terakhir file ditulis. |
| `{ext}` `{category}` | Ekstensi dan kategori file. |
| `{source}` | Situs tempat file diunduh. |

Tujuan tanpa placeholder dipakai apa adanya jika diawali drive (`D:\Archives`) atau `\\`. Selain itu, jalurnya dihitung dari folder profil pengguna Anda.

## Duplikat

**Saat file tiba.** Jika **Periksa duplikat di tujuan** aktif (bawaan), nousort membandingkan file baru dengan file berukuran sama di folder tujuannya. Jika ada yang identik menurut hash penuh, aksi di **Pengaturan › Duplikat** berlaku:

- **Hapus** (bawaan): salinan baru masuk ke Recycle Bin.
- **Tanya**: file masuk ke Tinjau, ditandai sebagai duplikat.
- **Simpan keduanya**: file dipindah dengan nama ` (2)`.

**Pemindaian seluruh drive.** Di **Duplikat**, pilih drive (disk lokal dicentang, drive USB tidak) lalu mulai pindai:

1. File dikelompokkan menurut ukuran; file di bawah 1 KB diabaikan.
2. File berukuran sama dibandingkan dengan hash 64 KB pertamanya.
3. Kandidat yang tersisa dibandingkan dengan hash BLAKE3 dari seluruh isinya.

Pengecualian bawaan adalah `Windows`, `Program Files*`, `ProgramData`, `$Recycle.Bin`, `System Volume Information`, `AppData`, `node_modules`, dan `.git`, dan daftarnya bisa diubah. Apa pun isi daftar itu, pemindaian tidak pernah masuk ke folder berawalan titik, folder tersembunyi atau sistem, folder Windows dan program yang disebut di [Jaminan keamanan](#jaminan-keamanan) dan, selama **Lewati folder proyek** aktif, folder proyek; grup yang punya salinan di folder seperti itu tidak ditampilkan. Grup ditampilkan dari yang terbesar. Kebijakan simpan (**simpan salinan yang tertata**, **simpan terbaru**, **simpan terlama**) memilih satu salinan per grup, dan Anda bisa membalik pilihan salinan mana pun. Setiap grup menyimpan minimal satu salinan. Centang grup yang ingin dibersihkan (atau **Pilih semua yang tampil**); **Hapus N salinan** membuang salinan lebih dari grup yang dicentang sebagai satu sesi yang bisa diurungkan, setelah konfirmasi.

Pemindaian terjadwal (Mati / Mingguan / Bulanan, bawaan Mingguan) hanya membuat laporan dan notifikasi. Penghapusan selalu menunggu Anda. Pemindaian ini tidak dimulai saat PC memakai baterai, dan yang dibatalkan atau terputus dicoba lagi sehari kemudian.

## Baris perintah

`nousortctl.exe` berbicara dengan nousort yang sedang berjalan:

```text
nousortctl status          tampilkan apa yang sedang dikerjakan nousort
nousortctl tidy            rapikan semua folder yang dipantau sekarang
nousortctl pause [menit]   jeda selama <menit>, atau sampai dilanjutkan
nousortctl resume          lanjutkan setelah jeda
nousortctl scan            pindai duplikat di disk lokal (hanya laporan)
nousortctl undo [sesi]     urungkan sesi terakhir, atau sesi dengan nomor ini
nousortctl sort <jalur>    rapikan file ini, atau file di folder ini, sekali saja
nousortctl settings        buka jendela pengaturan (menjalankan nousort bila perlu)
nousortctl quit            hentikan nousort

nousortctl preview         apa yang akan terjadi pada file di folder dipantau
nousortctl history [teks]  apa yang sudah dilakukan, terbaru dulu, dengan nomor sesi
nousortctl stats           jumlah file yang dirapikan dan ruang yang dibebaskan
nousortctl large <folder>  file terbesar di dalam sebuah folder
nousortctl empty <folder>  folder kosong di dalam sebuah folder
```

Lima yang terakhir hanya melihat: tidak mengubah apa pun, tetap bisa dipakai saat nousort tidak berjalan, dan mencetak JSON dengan `--json`.
`sort` tidak membuat foldernya dipantau. File tersembunyi dan file sistem, folder proyek, serta folder milik Windows tetap dibiarkan, dan nousort dijalankan bila perlu.

Kode keluar: 0 berhasil, 1 jika nousort tidak berjalan atau tidak menjawab, 2 untuk salah pemakaian.
Menjalankan `nousort.exe` untuk kedua kalinya membuka jendela pengaturan milik nousort yang sedang berjalan.
Pesan `nousortctl` mengikuti bahasa yang dipilih di aplikasi.

## File dan folder

| Apa | Di mana |
|---|---|
| `config.toml` (dan `config.toml.bak`), `review.json`, `journal.jsonl`, `scan.json`, `schedule.json`, `hashes.json` (hash file besar, tanpa namanya), `kept.json` (file yang Anda biarkan di tempatnya, diingat selama masih ada dan tidak berubah; `kept.json.new` memuat yang terbaru sampai daftarnya ditulis), `copied.json` (file yang sudah disalin oleh aturan salin), `stats.json` (jumlah per hari dan jenis file), `status.txt` (jawaban untuk `nousortctl status`) | `%APPDATA%\nousort\` |
| `*.bad` (`config.toml` atau `review.json` yang tidak terbaca, disisihkan) | `%APPDATA%\nousort\` |
| Log (`nousort.log`, dan `nousort.log.old` setelah 1 MB) | `%LOCALAPPDATA%\nousort\` |
| Ikon notifikasi `nousort.png` | `%LOCALAPPDATA%\nousort\` |
| Data WebView2 | `%LOCALAPPDATA%\nousort\webview2\` |

Konfigurasi disimpan secara atomik, dan versi sebelumnya disimpan sebagai `config.toml.bak`. Jika `config.toml` tidak bisa dibaca, cadangannya dipakai dan Beranda menampilkan catatan. Jurnal urungkan disimpan 30 hari secara bawaan.

**`NOUSORT_CONFIG_DIR`.** Jika variabel lingkungan ini diisi, semua yang ditulis nousort masuk ke folder tersebut (log ke `<dir>\log\nousort.log`). Dalam mode sandbox ini nousort tidak pernah menulis kunci Run, memakai ID notifikasi tersendiri, dan mulai **tanpa folder dipantau** (tambahkan folder uji sendiri). Sandbox juga instance terpisah: tidak menyerahkan diri ke nousort biasa atau sandbox lain, dan tidak menerima perintah dari mereka. `nousortctl` hanya berbicara dengan sandbox jika dijalankan dengan `NOUSORT_CONFIG_DIR` yang sama. Mode ini untuk pengujian:

```powershell
$env:NOUSORT_CONFIG_DIR = "$env:TEMP\nousort-test"
.\nousort.exe
```

### Registry

nousort hanya menulis kunci berikut, semuanya di `HKEY_CURRENT_USER`:

| Kunci | Nilai | Kapan |
|---|---|---|
| `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` | `nousort` | Hanya selama **Mulai bersama Windows** aktif. Dihapus saat sakelarnya dimatikan. |
| `HKCU\Software\Classes\AppUserModelId\nousort.app` | nama dan ikon untuk notifikasi | Ditulis setiap kali mulai, agar Windows bisa menampilkan toast nousort. |
| `HKCU\Software\Classes\*\shell\nousort.sort` dan `HKCU\Software\Classes\Directory\shell\nousort.sort` | entri Explorer **Rapikan dengan nousort** | Hanya selama **Entri klik kanan Explorer** di **Pengaturan › Aplikasi** aktif (bawaannya mati). Dihapus saat dimatikan. Di Windows 11 entri ini kemungkinan ada di **Tampilkan opsi lainnya**. |

## Menghapus instalasi

1. Tutup nousort: menu tray › **Quit**, atau `nousortctl quit`.
2. Hapus entri startup. Mematikan **Mulai bersama Windows** sebelum menutup sudah melakukannya; jika tidak:
   ```powershell
   Remove-ItemProperty -Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name nousort -ErrorAction SilentlyContinue
   ```
3. Hapus ID notifikasi:
   ```powershell
   Remove-Item -Path 'HKCU:\Software\Classes\AppUserModelId\nousort.app' -Recurse -ErrorAction SilentlyContinue
   ```
4. Hapus entri Explorer, jika pernah dinyalakan dan belum dimatikan lagi:
   ```powershell
   Remove-Item -LiteralPath 'HKCU:\Software\Classes\*\shell\nousort.sort', 'HKCU:\Software\Classes\Directory\shell\nousort.sort' -Recurse -ErrorAction SilentlyContinue
   ```
5. Hapus folder program dan folder data:
   ```powershell
   Remove-Item -Recurse -Force C:\nousort, "$env:APPDATA\nousort", "$env:LOCALAPPDATA\nousort"
   ```
   Ganti dengan folder program Anda jika nousort diekstrak di tempat lain. Menghapus `%APPDATA%\nousort` juga menghapus jurnal urungkan, jadi lakukan hanya jika Anda tidak perlu mengurungkan apa pun lagi.

File yang sudah dirapikan tetap berada di tempat nousort menaruhnya.

## Build dari source

Repositori ini adalah Cargo workspace:

- **`nousort-core`** tidak bergantung pada platform: konfigurasi, aturan, klasifikasi, filter, pengelompokan duplikat, jurnal, dan antrean Tinjau. Bisa dibuild dan dites di OS apa pun dengan `cargo test -p nousort-core`. Halaman pengaturan juga punya tes, yang hanya memerlukan [Node.js](https://nodejs.org): `node --test crates/nousort/tests/page/page.test.cjs`.
- **`nousort`** adalah aplikasi Windows. Menghasilkan `nousort.exe` (tray dan pengaturan) dan `nousortctl.exe` (konsol).

Di Windows dengan toolchain MSVC: `cargo build --release`.
Dari Linux, cross-compile dengan [cargo-xwin](https://github.com/rust-cross/cargo-xwin):

```sh
cargo xwin build --release --target x86_64-pc-windows-msvc
```

Untuk membuat zip rilis sendiri, taruh kedua exe dan `THIRD-PARTY-NOTICES.txt` di `out/`:

```sh
mkdir -p out
cp target/release/nousort.exe target/release/nousortctl.exe out/
sh scripts/notices.sh x86_64-pc-windows-msvc > out/THIRD-PARTY-NOTICES.txt
sh scripts/dist.sh          # menulis dist/nousort-<versi>-windows-x64.zip
```

## Keterbatasan yang diketahui

- **Pemulihan dari Recycle Bin bersifat upaya terbaik.** Urungkan mencari item di Recycle Bin lalu memulihkannya. Jika Recycle Bin sudah dikosongkan atau item sudah dipulihkan manual, urungkan melaporkannya sebagai "tidak bisa diurungkan". Pemulihan yang diselesaikan shell lebih dari 30 detik terlambat belum dites.
- **Tombol notifikasi hanya berfungsi selama nousort berjalan.** Mengklik toast lama di Action Center setelah restart tidak melakukan apa pun.
- **File besar bisa menunda pekerjaan lain.** Meng-hash file yang sangat besar, atau menyalinnya ke drive lain, menahan engine sampai selesai. Jendela pengaturan tetap responsif.
- **Ukuran Recycle Bin diperkirakan.** Jika Windows tidak mencatat ukuran maksimum Recycle Bin, nousort menganggapnya 5 % dari drive. File yang mendekati batas sebenarnya bisa membuat Windows bertanya sebelum menghapusnya permanen.
- **Perbandingan nama tanpa huruf besar-kecil memakai lowercase sederhana,** bukan tabel upcase NTFS yang persis. Ini hanya berpengaruh pada nama non-Latin langka yang hanya berbeda huruf besar-kecilnya.
- **Riwayat urungkan kedaluwarsa per entri.** Setelah 30 hari (bawaan), entri dibuang satu per satu, jadi sesi di batas waktu mungkin hanya bisa diurungkan sebagian.
- **Belum diverifikasi di semua kondisi:** pemindahan antar-drive yang sumbernya tidak bisa dihapus setelah disalin, klik nyata di tray dan toast, serta dialog konfirmasi hapus permanen dicek lewat kode dan unit test, belum di desktop sungguhan.
- **Belum ada code signing,** jadi SmartScreen bisa memberi peringatan.

## Lisensi

nousort dilisensikan di bawah [MIT](LICENSE-MIT) atau [Apache-2.0](LICENSE-APACHE), sesuai pilihan Anda.
Lisensi crate pihak ketiga tercantum di `THIRD-PARTY-NOTICES.txt` di dalam zip rilis.
Kecuali Anda menyatakan lain, setiap kontribusi yang Anda kirim dilisensikan dengan ketentuan yang sama.
