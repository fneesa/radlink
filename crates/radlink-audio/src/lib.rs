//! Lapisan audio gateway: enumerasi perangkat (CPAL), pemilihan perangkat yang stabil,
//! analisis level, deteksi clipping/senyap, buffer berukur latensi, dan sumber uji sintetis.
//!
//! Catatan keterbatasan:
//! - Pemilihan lewat `by_path`/`usb_serial` hanya mencocokkan ID/alamat yang dilaporkan CPAL.
//!   Belum diuji dengan soundcard USB nyata (tidak ada di mesin pengembangan).
//! - Belum ada stream capture/playback ke radio. Yang ada: enumerasi, analisis, dan uji
//!   loopback sintetis. Tidak ada suara yang dikirim ke perangkat mana pun.

pub mod analysis;
pub mod devices;
