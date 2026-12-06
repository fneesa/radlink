# 02 — Skema Awal Compatibility Database

Database disimpan sebagai berkas TOML/JSON terversi di `data/compatibility/` dan dimuat ke memori saat start. Format persis dapat berubah pada tahap implementasi; yang tetap adalah **entitas, field wajib, dan aturan status**.

## 1. Entitas dan relasi

| Entitas | Deskripsi | Relasi utama |
|---|---|---|
| `Manufacturer` | Produsen kabel, chipset, atau radio | 1 → N RadioModel, CableModel |
| `UsbChipset` | Chip USB-to-serial (CH340/CH341, CP210x, FTDI, Prolific, dll.) | 1 → N UsbDeviceSignature |
| `UsbDeviceSignature` | VID/PID (+ string descriptor opsional) | N → 1 UsbChipset |
| `PortInterface` | Jenis antarmuka: COM port, interface lain | — |
| `CableModel` | Kabel pemrograman tertentu | → UsbChipset, PortInterface, CapabilityProfile |
| `RadioModel` | Model radio | → Manufacturer, RadioProtocol |
| `RadioVariant` | Varian/regional/band dari model | N → 1 RadioModel |
| `FirmwareProfile` | Rentang firmware yang diuji | N → 1 RadioVariant |
| `RadioProtocol` | Keluarga protokol (mis. nama adapter) | 1 → N ProtocolVersion |
| `ProtocolVersion` | Versi spesifik protokol | — |
| `CapabilityProfile` | Kapabilitas per kombinasi (radio/variant/firmware/cable/OS) | → EvidenceSource, CompatibilityTest |
| `ManualException` | Langkah manual yang wajib untuk model/firmware tertentu | → RadioModel / FirmwareProfile |
| `CompatibilityTest` | Catatan satu sesi uji hardware | → CapabilityProfile |
| `EvidenceSource` | Sumber bukti (dokumen, log uji, rekaman) | — |
| `KnownIssue` | Masalah diketahui dan batasannya | → entitas terkait |

## 2. Field wajib per entitas (ringkas)

**UsbDeviceSignature**
- `vid`, `pid` (hex 4 digit), `chipset_id`
- `manufacturer_string` dan `product_string` (opsional, hanya sebagai pembantu)
- `confidence_hint` — seberapa spesifik signature ini (VID/PID chipset umum = rendah)

**CableModel**
- `id`, `display_name`, `manufacturer_id`
- `chipset_id`, `expected_signatures[]`
- `connector_family` (informasi saja; **bukan bukti kompatibilitas**)
- `pinout_source` — `none` | `vendor_doc` | `measured` (hanya jika ada sumber)
- `evidence` — daftar `EvidenceSource`
- `status` — `experimental` | `partially_verified` | `verified` | `unsupported`

**RadioModel / RadioVariant / FirmwareProfile**
- Identitas: manufacturer, model, varian/regional, versi firmware (jika protokol membacanya)
- `protocol_id`, `protocol_version`
- `identification_method` — `protocol_self_report` | `inferred` | `manual_only`
- `manual_exception_id` (opsional)

**CapabilityProfile**
- `radio_ref`, `cable_ref`, `os_versions_tested[]`, `driver_versions_tested[]`
- `detect`, `identify`, `read`, `edit`, `write`, `verify` — masing-masing bernilai status
- `tested_on` (tanggal), `app_version`, `notes`
- `limitations[]` — wajib ada jika status < `verified`

**EvidenceSource**
- `id`, `type` — `doc` | `hardware_test` | `capture` | `community_report`
- `reference` (URL/berkas), `retrieved_on`, `license_note`
- Catatan: **laporan komunitas bukan bukti `verified`** kecuali diuji ulang oleh tim.

**CompatibilityTest**
- `id`, `date`, `app_version`, `os`, `driver_version`
- `cable_ref`, `radio_ref`, `firmware_seen`
- `steps[]` dengan hasil per langkah (detect/identify/read/write/verify)
- `raw_log_ref` — referensi log, bukan isi log
- `result` — `pass` | `partial` | `fail`

**ManualException**
- `radio_ref`, `firmware_range`
- `required_steps` — teks instruksi singkat dan spesifik
- `reason` — alasan teknis, wajib
- `evidence` — wajib ada

## 3. Aturan status (ditegakkan oleh validator)

| Status | Syarat minimum |
|---|---|
| `unsupported` | Ada catatan alasan. |
| `experimental` | Ada minimal satu `EvidenceSource`; belum diuji end-to-end. |
| `partially_verified` | Ada `CompatibilityTest` `pass` untuk sebagian kapabilitas. |
| `verified` | Ada `CompatibilityTest` `pass` untuk kapabilitas yang diklaim, pada OS/driver yang tercatat, dengan log tersimpan. |

Aturan keras:
- **Deteksi USB saja tidak pernah menaikkan status di atas `experimental`** untuk kapabilitas `identify`, `read`, atau `write`.
- `write = verified` hanya jika `read` dan `verify` juga `verified` untuk pasangan yang sama.
- Setiap kapabilitas `< verified` wajib punya `limitations[]` tidak kosong.
- `ManualException` wajib terikat ke firmware/model tertentu, tidak boleh bersifat global.

## 4. Contoh (ilustrasi, bukan data nyata)

```toml
# Contoh struktur — nilai VID/PID dan nama bersifat placeholder.
[[usb_chipset]]
id = "chipset_example_a"
name = "Contoh chipset USB-to-serial"

[[usb_device_signature]]
vid = "0x0000"          # GANTI dengan nilai hasil pengukuran descriptor
pid = "0x0000"
chipset_id = "chipset_example_a"
confidence_hint = "low" # chipset umum, tidak unik

[[cable]]
id = "cable_example_1"
display_name = "Kabel contoh (placeholder)"
chipset_id = "chipset_example_a"
connector_family = "unknown"
pinout_source = "none"
status = "experimental"

[[cable.evidence]]
evidence_id = "ev_0001"

[[capability_profile]]
radio_ref = "radio_placeholder"
cable_ref = "cable_example_1"
detect = "experimental"
identify = "unsupported"
read = "unsupported"
edit = "unsupported"
write = "unsupported"
verify = "unsupported"
limitations = ["Belum ada pengujian hardware"]
```

## 5. Penanganan kecocokan kabel

Urutan bukti (dari terkuat):
1. Kecocokan VID/PID **dan** serial/string descriptor khusus kabel.
2. Kecocokan VID/PID chipset **dan** nama port/driver yang khas.
3. Kecocokan VID/PID chipset saja → `confidence = low`, UI menyatakan "kemungkinan chipset X; kabel belum pasti".
4. Tidak ada kecocokan → "kabel belum dikenal" + data perangkat untuk laporan.

Konektor fisik dan nama dagang **tidak** dipakai sebagai bukti.

Jika beberapa kabel cocok dengan satu signature, hasilnya adalah **ambiguous** dan aplikasi menampilkan daftar kandidat; tidak memilih satu secara acak.

## 6. Versioning dan pembaruan

- `manifest.toml` memuat: `schema_version`, `data_version`, `released_on`, `source_summary`, `changelog`.
- Pembaruan database diunduh/diimpor terpisah dari binary, dan diverifikasi checksum-nya sebelum dipakai.
- Setiap entri yang diubah wajib mencantumkan sumber dan tanggal di changelog.
