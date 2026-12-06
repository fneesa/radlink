# Dokumentasi RADLINK

Paket rancangan awal untuk aplikasi desktop deteksi dan pengelolaan radio HT (Windows, Rust).

Status: **Draft rancangan — belum diverifikasi hardware. Belum ada kode produksi.**

| Dokumen | Isi |
|---|---|
| [00 — PRD dan ringkasan](00-prd-ringkasan.md) | Tujuan, lingkup, requirement, metrik, fakta vs hipotesis |
| [01 — Arsitektur dan alur deteksi](01-arsitektur-dan-alur-deteksi.md) | Diagram komponen, sequence One-Plug, state machine, workspace, evaluasi framework |
| [02 — Skema Compatibility Database](02-skema-compatibility-database.md) | Entitas, field, aturan status, penanganan kabel |
| [03 — Kontrak trait Rust](03-kontrak-trait.md) | Sketsa trait Device Monitor, Port, Cable, Protocol Adapter, Radio Core |
| [04 — Rencana pengujian](04-rencana-pengujian.md) | Unit, mock, HIL, matriks hardware, kriteria lulus |
| [05 — Risiko, asumsi, dan keputusan](05-risiko-keputusan.md) | Keputusan, pertanyaan terbuka, risiko, blocker |

Prinsip utama: **One-Plug Auto Detection tanpa tombol HT**, deteksi pasif tanpa tulis, status yang jujur per tahap, dan kompatibilitas hanya berdasarkan bukti uji.


## Lini Gateway

- [gateway/DECISIONS.md](gateway/DECISIONS.md) — keputusan terkunci dan pertanyaan terbuka
- [gateway/HARDWARE-VERIFICATION.md](gateway/HARDWARE-VERIFICATION.md) — audit Tahap 0
