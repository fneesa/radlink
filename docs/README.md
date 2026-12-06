# Dokumentasi RADLINK

Satu repo, satu workspace, dua lini produk (keputusan G-01..G-04). Alur: radio disetel di **Programming**, lalu diarahkan ke **Gateway**.

## Programming (setel radio; Windows + Linux via web)
Status: Tahap 1 selesai dan terbukti hanya di build/tes; belum diuji dengan kabel/radio nyata.

| Dokumen | Isi |
|---|---|
| [00 — PRD dan ringkasan](programming/00-prd-ringkasan.md) | Tujuan, lingkup, requirement, fakta vs hipotesis |
| [01 — Arsitektur dan alur deteksi](programming/01-arsitektur-dan-alur-deteksi.md) | Komponen, sequence One-Plug, workspace (rekomendasi framework di sini sudah usang: kini GPUI) |
| [02 — Skema Compatibility Database](programming/02-skema-compatibility-database.md) | Entitas, field, aturan status |
| [03 — Kontrak trait Rust](programming/03-kontrak-trait.md) | Sketsa trait |
| [04 — Rencana pengujian](programming/04-rencana-pengujian.md) | Unit, mock, HIL, kriteria lulus |
| [05 — Risiko dan keputusan](programming/05-risiko-keputusan.md) | Keputusan, pertanyaan terbuka, risiko |

## Gateway (bridge VHF/UHF, base station; Linux + Windows)
Status: Tahap 1 (logika + mock). Tidak ada integrasi hardware.

| Dokumen | Isi |
|---|---|
| [DECISIONS](gateway/DECISIONS.md) | Keputusan terkunci, dampak lintas-OS, status |
| [HARDWARE-VERIFICATION](gateway/HARDWARE-VERIFICATION.md) | Audit Tahap 0: fakta, asumsi, blocker |

Prinsip bersama: deteksi/probe pasif, status jujur, kompatibilitas hanya berdasarkan bukti uji, tidak ada TX otomatis.
