//! The one thing str0m does not tell about an offer: whose track a media section carries.

use std::collections::HashMap;

/// Media section to participant. LiveKit names the stream `<participant>|<track>`, or only
/// `<participant>`.
pub fn owners(offer: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut mid = None;
    for line in offer.lines() {
        if line.starts_with("m=") {
            mid = None;
        } else if let Some(m) = line.strip_prefix("a=mid:") {
            mid = Some(m.trim().to_string());
        } else if let (Some(id), Some(m)) = (line.strip_prefix("a=msid:"), &mid) {
            if let Some(owner) = id.split([' ', '|']).next().filter(|o| !o.is_empty() && *o != "-") {
                out.insert(m.clone(), owner.to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_offer_tells_whose_track_it_is() {
        let offer = "v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:0\r\n\
                     m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:1\r\na=msid:PA_x|TR_y TR_y\r\na=sendonly\r\n\
                     m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:2\r\na=msid:PA_z TR_w\r\n\
                     m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:3\r\na=inactive\r\n";
        let o = owners(offer);
        assert_eq!(o.get("1").map(String::as_str), Some("PA_x"));
        assert_eq!(o.get("2").map(String::as_str), Some("PA_z"));
        assert_eq!(o.len(), 2, "no owner without a track: {o:?}");
    }
}
