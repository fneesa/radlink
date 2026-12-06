# 01 — Arsitektur, Alur Deteksi, dan State Machine

## 1. Diagram komponen

```mermaid
flowchart LR
    subgraph UI[Desktop UI]
        DASH[Dashboard]
        DEVP[Halaman Perangkat]
        EDIT[Editor Konfigurasi]
        LOG[Riwayat & Diagnostik]
    end

    subgraph CORE[Core (Rust)]
        ORCH[Orchestrator / State Machine]
        DM[Device Monitor]
        UD[USB & Driver Manager]
        PM[Port Manager]
        CID[Cable Identification Layer]
        RPD[Radio Protocol Detector]
        RCL[Radio Compatibility Layer]
        RC[Radio Core<br/>model data netral merek]
        AT[AutoTone Sync Mode A]
        DB[(Compatibility DB)]
        DIAG[Diagnostics & Logging]
    end

    subgraph OS[OS / Hardware]
        WIN[Windows PnP / WM_DEVICECHANGE]
        USB[USB stack & driver serial]
        COM[COM port]
    end

    DASH --> ORCH
    DEVP --> ORCH
    EDIT --> RC
    LOG --> DIAG
    WIN --> DM --> ORCH
    ORCH --> UD --> USB
    ORCH --> PM --> COM
    ORCH --> CID --> DB
    ORCH --> RPD
    RPD --> RCL
    RCL --> RC
    RC --> AT
    RCL --> DB
    ORCH --> DIAG
```

### Prinsip dependensi
- UI hanya bicara ke Orchestrator dan Radio Core via DTO; tidak memuat logika protokol.
- Compatibility DB dibaca lewat repositori; tidak ada `if model == ...` di inti.
- Transport (USB/serial) di belakang trait; logika protokol tidak tahu apakah itu COM port atau mock.

## 2. Sequence diagram — One-Plug Auto Detection

```mermaid
sequenceDiagram
    autonumber
    actor U as Pengguna
    participant OS as Windows PnP
    participant DM as Device Monitor
    participant UD as USB & Driver
    participant PM as Port Manager
    participant CID as Cable ID
    participant ORC as Orchestrator
    participant UI as UI

    U->>OS: Colok kabel USB
    OS-->>DM: Event arrival (WM_DEVICECHANGE / PnP)
    DM->>DM: Debounce (tunggu event stabil)
    DM->>ORC: DeviceArrived(candidate)
    ORC->>UI: Status "USB terdeteksi"
    ORC->>UD: Baca descriptor (VID/PID, string, interface)
    UD-->>ORC: UsbDescriptor
    ORC->>UI: Status "Memeriksa driver"
    ORC->>UD: Cek driver & akses
    alt Driver bermasalah
        UD-->>ORC: DriverProblem(kode)
        ORC->>UI: Petunjuk perbaikan (tanpa instal diam-diam)
    else Driver OK
        ORC->>PM: Cari COM port untuk perangkat
        PM-->>ORC: PortInfo (atau ambiguous / none)
        ORC->>CID: Identifikasi kabel(UsbDescriptor, PortInfo)
        CID-->>ORC: CableMatch(kandidat, confidence, bukti)
        ORC->>UI: Status "Kabel teridentifikasi" / "Kabel tidak dikenal"
        opt Kabel dikenal & protokol tersedia
            ORC->>ORC: Probe PASIF / identifikasi terdokumentasi (read-only)
            Note over ORC: Tidak ada byte tulis.<br/>Timeout + circuit breaker.
            ORC->>UI: Status "Radio teridentifikasi" atau "Radio belum dapat diidentifikasi"
        end
    end
    U->>OS: Cabut kabel
    OS-->>DM: Event removal
    DM->>ORC: DeviceRemoved
    ORC->>UI: Status "Koneksi terputus"; batalkan operasi aman
```

### Catatan
- Langkah "Probe PASIF" hanya ada jika protokol model kandidat terdokumentasi sebagai read-only. Untuk kabel tanpa protokol terdokumentasi, langkah ini dilewati.
- Setiap langkah punya timeout. Jika tidak ada respons, status jatuh ke "Radio belum dapat diidentifikasi", bukan retry membabi buta.

## 3. State machine status perangkat

Status dibagi per **tahap**, bukan satu indikator "Connected".

```mermaid
stateDiagram-v2
    [*] --> MenungguPerangkat
    MenungguPerangkat --> UsbTerdeteksi: DeviceArrived (debounced)
    UsbTerdeteksi --> MemeriksaDriver: descriptor terbaca
    UsbTerdeteksi --> PerangkatTidakDidukung: descriptor tidak dikenal (info saja)
    MemeriksaDriver --> DriverBermasalah: driver/akses gagal
    MemeriksaDriver --> PortDitemukan: driver OK
    PortDitemukan --> PortBusy: port dipakai proses lain
    PortDitemukan --> KabelTeridentifikasi: CableMatch confidence >= ambang
    PortDitemukan --> KabelTidakDikenal: tidak ada kecocokan
    KabelTeridentifikasi --> MencobaIdentifikasiRadio: protokol terdokumentasi
    KabelTeridentifikasi --> SiapTanpaRadio: tidak ada protokol read-only
    MencobaIdentifikasiRadio --> RadioTeridentifikasi: respons valid, keyakinan memadai
    MencobaIdentifikasiRadio --> RadioBelumDapatDiidentifikasi: timeout / respons tak valid
    RadioTeridentifikasi --> SiapMembaca: kapabilitas read = verified/partially_verified
    SiapMembaca --> SiapMengedit: konfigurasi terbaca & valid
    SiapMengedit --> SiapMenulis: perubahan divalidasi
    SiapMenulis --> Menulis: konfirmasi eksplisit
    Menulis --> Terverifikasi: read-back cocok
    Menulis --> GagalTulis: error / timeout / disconnect
    GagalTulis --> MemeriksaManual: data tidak pasti

    DriverBermasalah --> MenungguPerangkat: perangkat dicabut
    PortBusy --> MenungguPerangkat: perangkat dicabut
    KabelTidakDikenal --> MenungguPerangkat: perangkat dicabut
    SiapTanpaRadio --> MenungguPerangkat: perangkat dicabut
    RadioBelumDapatDiidentifikasi --> MenungguPerangkat: perangkat dicabut
    SiapMembaca --> MenungguPerangkat: perangkat dicabut
    SiapMengedit --> MenungguPerangkat: perangkat dicabut
    Terverifikasi --> MenungguPerangkat: perangkat dicabut
    Menulis --> MemeriksaManual: disconnect saat tulis
```

Aturan transisi:
- **Disconnect dari status apa pun** → kembali ke `MenungguPerangkat` (setelah membatalkan operasi aman dan mencatat log).
- **Disconnect saat `Menulis`** → masuk `MemeriksaManual`, bukan dianggap sukses atau gagal diam-diam.
- `Menulis` hanya dapat dimasuki dari `SiapMenulis`, yang hanya dapat dicapai dengan konfirmasi.

## 4. Pemetaan status ke label UI

| State internal | Label UI (Bahasa Indonesia) |
|---|---|
| MenungguPerangkat | Menunggu perangkat |
| UsbTerdeteksi | USB terdeteksi |
| MemeriksaDriver | Memeriksa driver |
| DriverBermasalah | Driver bermasalah — lihat petunjuk |
| PortDitemukan | Port ditemukan |
| PortBusy | Port sedang dipakai aplikasi lain |
| KabelTeridentifikasi | Kabel teridentifikasi (keyakinan: …) |
| KabelTidakDikenal | Kabel belum dikenal |
| MencobaIdentifikasiRadio | Mencoba identifikasi radio |
| RadioTeridentifikasi | Radio teridentifikasi (keyakinan: …) |
| RadioBelumDapatDiidentifikasi | Perangkat terdeteksi, radio belum dapat diidentifikasi |
| SiapMembaca / SiapMengedit / SiapMenulis | Siap membaca / mengedit / menulis setelah konfirmasi |
| PerangkatTidakDidukung | Perangkat belum didukung |
| Menulis / Terverifikasi / GagalTulis | Menulis… / Terverifikasi / Gagal menulis |
| MemeriksaManual | Memerlukan pemeriksaan manual |

## 5. Kapabilitas dipisah dari status

Setiap pasangan model/firmware punya empat kapabilitas independen:

| Kapabilitas | Nilai |
|---|---|
| detect | unknown / experimental / partially_verified / verified / unsupported |
| identify | sama |
| read | sama |
| edit | sama (hanya dapat `verified` jika parser & validasi teruji) |
| write | sama (wajib read-back jika protokol mendukung) |
| verify | sama |

UI hanya menampilkan tombol "Tulis" bila `write` ≥ `partially_verified` **dan** konfirmasi diberikan.

## 6. Struktur workspace yang diusulkan

```
RADLINK/
├── Cargo.toml                 # workspace
├── docs/                      # dokumen rancangan (folder ini)
├── data/
│   └── compatibility/         # database kompatibilitas (versi terpisah)
│       ├── manifest.toml      # versi, sumber, changelog
│       ├── cables/
│       ├── chipsets/
│       └── radios/
├── crates/
│   ├── radlink-domain/        # model domain netral merek, validasi
│   ├── radlink-transport/     # trait Transport + implementasi serial & mock
│   ├── radlink-usb/           # descriptor USB, enumerasi, driver check (Windows)
│   ├── radlink-ports/         # Port Manager
│   ├── radlink-monitor/       # Device Monitor + debounce
│   ├── radlink-cable/         # Cable Identification Layer
│   ├── radlink-protocol/      # trait ProtocolAdapter + registri
│   ├── radlink-adapters/      # adapter per keluarga protokol (tahap 2)
│   ├── radlink-compat/        # repositori Compatibility DB
│   ├── radlink-tone/          # AutoTone Sync Mode A (tahap 2)
│   ├── radlink-diag/          # logging, ekspor laporan, penyamaran serial
│   └── radlink-app/           # orchestrator + IPC ke UI
├── ui/                        # bergantung pada keputusan framework (lihat §7)
├── tests/
│   ├── fixtures/              # descriptor USB & respons protokol hasil rekaman
│   ├── integration/
│   └── hil/                   # skrip hardware-in-the-loop (manual/terjadwal)
└── tools/                     # alat validasi database, pembuatan laporan
```

Catatan: nama crate adalah usulan dan dapat berubah saat implementasi. Aturan dependensi utama: `domain` tidak bergantung pada crate lain; `protocol` dan `cable` tidak bergantung pada `ui`.

## 7. Evaluasi framework desktop Rust (Windows)

Evaluasi ini berbasis pengetahuan umum dan **harus diuji dengan spike sebelum keputusan final**. Tidak ada klaim kinerja yang sudah diukur.

| Kriteria | Tauri 2 (Rust + WebView) | egui / eframe | Slint | Iced |
|---|---|---|---|---|
| Kematangan UI "modern" dashboard | Tinggi (HTML/CSS/JS) | Sedang (immediate mode, cocok alat/inspeksi) | Tinggi (deklaratif) | Sedang |
| Ketergantungan runtime Windows | WebView2 (umumnya sudah ada di Win10/11) | Tidak ada | Tidak ada | Tidak ada |
| Integrasi USB/serial | Core di Rust, mudah | Core di Rust, mudah | Core di Rust, mudah | Core di Rust, mudah |
| Ukuran & performa | Sedang | Kecil | Kecil | Kecil |
| Lisensi | MIT/Apache | MIT/Apache | Perlu cek (beberapa mode komersial) | MIT |
| Keahlian tim | Perlu web frontend | Rust saja | Perlu bahasa DSL Slint | Rust saja |
| Risiko | Dua bahasa (Rust + frontend) | UI kurang "produk" | Ketentuan lisensi | Ekosistem lebih muda |

**Rekomendasi sementara:** Tauri 2, karena kebutuhan UI (dashboard, tabel kanal, status bertahap, wizard) paling cocok dengan web UI, dan inti tetap Rust. Keputusan final bergantung pada:
1. Spike: enumerasi USB + COM port + event arrival dalam Tauri.
2. Ketersediaan keahlian frontend tim.
3. Pemeriksaan lisensi WebView2 dan dependensi.

Jika tim tidak mau menambah stack web, egui adalah alternatif yang layak untuk Tahap 1.

## 8. Pilihan teknis untuk lapisan USB/serial (perlu spike)

| Kebutuhan | Kandidat | Catatan verifikasi |
|---|---|---|
| Daftar COM port + VID/PID | crate `serialport` | Pastikan field VID/PID/serial terisi di Windows untuk chipset target. |
| Descriptor USB detail | `nusb` (pure Rust) atau `rusb` (libusb) | `rusb`/libusb di Windows membutuhkan driver WinUSB/libusb; ini dapat **mengganggu driver serial bawaan**. Hindari kecuali perlu. |
| Event plug/unplug Windows | WM_DEVICECHANGE / `RegisterDeviceNotification` via crate `windows` | Alternatif: polling `serialport::available_ports()` dengan debounce. Bandingkan latensi dan beban. |

Keputusan awal: **utamakan API Windows PnP dan data COM port**; hindari akses USB mentah kecuali benar-benar diperlukan, karena akses mentah dapat memerlukan driver berbeda dan merusak port yang sudah berfungsi.
