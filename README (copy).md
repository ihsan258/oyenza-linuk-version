# Oyenza Studio for Linux (unofficial port)

**🇮🇩 [Bahasa Indonesia](#-bahasa-indonesia) · 🇬🇧 [English](#-english)**

<p align="center">
  <img src="docs/images/island-compact.png" alt="The island at the top of the screen on Linux Mint Cinnamon"><br>
  <img src="docs/images/island-open.png" alt="The island opened on the Today page">
</p>

> Port Linux dari **Oyenza Studio** karya Luca Cadalora / Jatevo Labs. · A Linux port of **Oyenza Studio** by Luca Cadalora / Jatevo Labs.
> Original project / Proyek asli: https://github.com/lucacadalora/oyenza-studio (MIT)

---

## 🇮🇩 Bahasa Indonesia

### Tentang proyek ini

Ini adalah **Dynamic Island (notch) untuk Linux Mint Cinnamon**: panel kecil di tepi atas layar yang melebar saat kursor diarahkan ke sana, berisi musik yang sedang diputar, timer, tugas, kalender, dan lainnya.

**Ini bukan aplikasi yang saya buat dari nol.** Aplikasi aslinya, **Oyenza Studio**, dibuat oleh **Luca Cadalora / Jatevo Labs** untuk Windows dan macOS: https://github.com/lucacadalora/oyenza-studio. Saya hanya membawanya ke Linux. Desain, logika, dan sebagian besar fiturnya adalah karya pembuat aslinya.

**Siapa saya:** pengguna Linux pemula yang baru belajar pemrograman. Proyek ini cara saya belajar, dan **sebagian besar kode port Linux ini ditulis oleh Claude** (AI buatan Anthropic). Pembagian kerjanya:

| Saya | Claude |
|---|---|
| Menentukan tujuan: aplikasi ini harus jalan native di Linux Mint 22.3 | Membaca dan memahami kode aslinya (±130 ribu baris Rust) |
| Menjalankan dan mencoba di laptop saya sendiri | Menulis backend Linux dan paket `.deb` |
| Melaporkan apa yang rusak (ikon tray, seret file ke Shelf, posisi island terhadap panel) | Mereproduksi masalahnya di lingkungan uji, memperbaiki, dan menguji ulang |
| Menyusun repo dan rilis ini | Menulis dokumentasi teknis |

### Bagaimana aplikasi ini diubah menjadi native Linux

Aplikasi asli sudah memisahkan *apa yang dilakukan island* dari *platform tempat ia berjalan*. Versi macOS punya folder sendiri (`src/mac/`) yang berisi jendela, penggambar, dan layanan sistem, sementara halaman, tema, dan logikanya dipakai bersama. Karena itu port Linux dibuat sebagai "kembaran" folder itu, yaitu **`crates/poni/src/linux/`**, bukan menulis ulang aplikasinya:

- **Jendela:** GTK 3, dengan jendela tembus pandang tanpa bingkai yang menempel di atas layar.
- **Gambar:** cairo dan pango (di Mac: Core Graphics dan Core Text), dengan API menggambar yang sama persis, jadi semua halaman dan tema asli ikut jalan.
- **Musik:** protokol MPRIS, jadi Spotify, browser (YouTube), VLC, Rhythmbox, dan pemutar lain terbaca otomatis. Lirik tersinkron diambil dari LRCLIB.
- **Sistem:** baterai (UPower/sysfs), volume (`pactl`), deteksi aplikasi layar penuh (X11), statistik sistem (`/proc`), clipboard, folder XDG, dan jadwal sholat offline.

Catatan teknis lengkap, daftar file yang diubah, dan alasan setiap keputusan ada di [`docs/LINUX_PORT.md`](docs/LINUX_PORT.md).

**Cara mengujinya.** Sebelum dicoba di laptop saya, Claude menjalankan aplikasinya di server X virtual (Xvfb) dengan window manager Muffin milik Cinnamon, memakai pemutar musik tiruan dan screenshot untuk memeriksa tampilan, mengetik, seret-dan-lepas file, menu, dan penggunaan CPU (idle ±0%). Setelah itu saya mencobanya di Mint saya. Masalah yang ditemukan dan sudah diperbaiki:

1. **Mengetik di kolom tugas tidak bekerja** (ditemukan di pengujian virtual): window manager menolak memberi fokus keyboard. Diperbaiki dengan mengambil fokus secara langsung.
2. **Seret file ke Shelf tidak bekerja** (saya laporkan dari Mint saya, lalu direproduksi): jendela yang "tembus klik" tidak terlihat sebagai tujuan drop. Diperbaiki.
3. **Island berada di bawah panel**, bukan di tepi layar (saya laporkan): diperbaiki dengan memakai jendela *override-redirect* sehingga bisa tampil di atas panel.

### Fitur

- Musik dari pemutar mana pun (cover, lirik tersinkron, play/pause, seek)
- Timer fokus (Pomodoro), daftar tugas, kalender (Today)
- Shelf: seret file ke island, seret keluar lagi
- Waktu sholat dengan adzan, pengingat, notifikasi volume dan baterai
- Statistik sistem, Phone drop, semua tema asli (Classic, Oyen, Glass, Pill, Diorama)
- Tersembunyi otomatis saat aplikasi layar penuh
- Ringan: CPU idle ±0%, ditulis dengan Rust dan GTK (bukan Electron)

### Perbedaan dari Windows dan macOS, serta keterbatasan

- Tema **Glass** berupa kaca asap tembus pandang, karena X11 tidak punya blur sistem.
- **Tidak ada update otomatis**; versi baru berupa file `.deb` baru di Releases.
- **Belum ada:** rekaman Meeting notes, aplikasi Recorder, dan pembacaan Keychain di tab AI.
- Butuh sesi **X11** (bawaan Cinnamon). Di Wayland jalan lewat XWayland.
- **Belum teruji penuh:** ikon tray di semua kondisi, suara adzan, lirik dari server LRCLIB di setiap jaringan, tampilan HiDPI dan multi-monitor. Dicoba pada **Linux Mint Cinnamon (x86_64)** milik saya sendiri; di distro atau desktop lain belum.
- Ini proyek belajar dan **pasti masih ada bug**. Laporan lewat Issues sangat saya hargai.

### Unduh

Paket `.deb` ada di halaman **[Releases](../../releases)** repo ini.

### Kredit dan lisensi

- **Oyenza Studio** dibuat oleh **Luca Cadalora / Jatevo Labs**. Proyek asli: https://github.com/lucacadalora/oyenza-studio. Port ini **tidak resmi** dan tidak berafiliasi dengan mereka. Nama, logo, dan karya seni Oyen milik pembuat aslinya.
- Lisensi **MIT** (lihat [`LICENSE`](LICENSE)), sama dengan proyek asli. Pemberitahuan pihak ketiga ada di [`THIRD-PARTY-NOTICES.txt`](THIRD-PARTY-NOTICES.txt); font Outfit berlisensi SIL OFL 1.1.
- Port Linux dibuat dengan bantuan **Claude** (Anthropic).
- Wallpaper pada screenshot bukan bagian dari proyek ini dan hanya tampak sedikit; hak ciptanya milik senimannya.

---

## 🇬🇧 English

### About this project

This is a **Dynamic Island (notch) for Linux Mint Cinnamon**: a small panel at the top of the screen that opens when you point at it, showing what's playing, a timer, tasks, a calendar, and more.

**This is not an app I made from scratch.** The original, **Oyenza Studio**, was made by **Luca Cadalora / Jatevo Labs** for Windows and macOS: https://github.com/lucacadalora/oyenza-studio. I only brought it to Linux. The design, the logic and most of the features are the original authors' work.

**Who I am:** a Linux beginner who is just learning to program. This project is how I'm learning, and **most of the Linux port's code was written by Claude** (an AI by Anthropic). How the work was split:

| Me | Claude |
|---|---|
| Set the goal: this app must run natively on Linux Mint 22.3 | Read and understood the original code (~130k lines of Rust) |
| Ran and tried it on my own laptop | Wrote the Linux backend and the `.deb` package |
| Reported what was broken (tray icon, dragging files to the Shelf, where the island sits relative to the panel) | Reproduced each problem in a test environment, fixed it and re-tested |
| Put this repository and its releases together | Wrote the technical documentation |

### How the app was turned into a native Linux app

The original already separates *what the island does* from *the platform it runs on*. The macOS version has its own folder (`src/mac/`) holding the window, the renderer and the system services, while pages, themes and logic are shared. So the Linux port is a "twin" of that folder, **`crates/poni/src/linux/`**, rather than a rewrite:

- **Window:** GTK 3, a borderless transparent window pinned to the top of the screen.
- **Drawing:** cairo and pango (on the Mac: Core Graphics and Core Text) behind the very same drawing API, so every original page and theme runs unchanged.
- **Music:** the MPRIS protocol, so Spotify, browsers (YouTube), VLC, Rhythmbox and other players are picked up automatically. Synced lyrics come from LRCLIB.
- **System:** battery (UPower/sysfs), volume (`pactl`), full-screen app detection (X11), system stats (`/proc`), clipboard, XDG folders and offline prayer times.

Full technical notes, the list of changed files and the reasoning behind each decision are in [`docs/LINUX_PORT.md`](docs/LINUX_PORT.md).

**How it was tested.** Before I tried it on my laptop, Claude ran the app on a virtual X server (Xvfb) with Cinnamon's own window manager, Muffin, using a fake music player and screenshots to check the look, typing, drag and drop, menus and CPU use (about 0% idle). Then I tried it on my Mint machine. Problems found and fixed:

1. **Typing in the task field didn't work** (found in the virtual tests): the window manager refused to give it keyboard focus. Fixed by taking focus directly.
2. **Dragging files to the Shelf didn't work** (I reported it from my Mint machine, then it was reproduced): a click-through window is invisible as a drop target. Fixed.
3. **The island sat below the panel** instead of at the screen edge (I reported it): fixed with an *override-redirect* window that can sit over the panel.

### Features

- Music from any player (cover art, synced lyrics, play/pause, seek)
- Focus timer (Pomodoro), tasks, calendar (Today)
- Shelf: drag files onto the island and back out
- Prayer times with the adzan, reminders, volume and battery notices
- System stats, Phone drop, all the original themes (Classic, Oyen, Glass, Pill, Diorama)
- Hides itself while an app is full screen
- Lightweight: about 0% CPU when idle, written in Rust and GTK (no Electron)

### Differences from Windows and macOS, and limitations

- The **Glass** theme is smoked translucent glass, because X11 has no system blur.
- **No self-update**; a new version is a new `.deb` on the Releases page.
- **Not available yet:** Meeting notes recording, the Recorder app and Keychain reads in the AI tab.
- Needs an **X11** session (Cinnamon's default). On Wayland it runs through XWayland.
- **Not fully verified:** the tray icon in every situation, adzan sound, lyrics from the LRCLIB server on every network, HiDPI and multi-monitor layouts. Tried on my own **Linux Mint Cinnamon (x86_64)** machine; not on other distros or desktops.
- This is a learning project and **there are surely still bugs**. Reports through Issues are very welcome.

### Download

The `.deb` package is on this repository's **[Releases](../../releases)** page.

### Credits and license

- **Oyenza Studio** was made by **Luca Cadalora / Jatevo Labs**. Original project: https://github.com/lucacadalora/oyenza-studio. This port is **unofficial** and not affiliated with them. The name, logo and Oyen artwork belong to the original authors.
- **MIT** license (see [`LICENSE`](LICENSE)), the same as the original. Third-party notices are in [`THIRD-PARTY-NOTICES.txt`](THIRD-PARTY-NOTICES.txt); the Outfit font is under the SIL OFL 1.1.
- The Linux port was made with the help of **Claude** (Anthropic).
- The wallpaper in the screenshots is not part of this project and only a sliver of it shows; its copyright belongs to its artist.
