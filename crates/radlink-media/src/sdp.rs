//! What str0m does not tell about an offer: whose track a media section carries, and its source.

use std::collections::HashMap;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Track {
    /// LiveKit names the stream `<participant>|<track>`, or only `<participant>`.
    pub owner: String,
    /// SSRC of its packets, if the offer tells it.
    pub source: Option<String>,
}

/// By media section. A section without a track is left out.
pub fn tracks(offer: &str) -> HashMap<String, Track> {
    let mut sources = HashMap::new();
    let mut out = HashMap::new();
    let mut mid = None;
    for line in offer.lines() {
        if line.starts_with("m=") {
            mid = None;
        } else if let Some(m) = line.strip_prefix("a=mid:") {
            mid = Some(m.trim().to_string());
        } else if let (Some(id), Some(m)) = (line.strip_prefix("a=msid:"), &mid) {
            if let Some(owner) = id.split([' ', '|']).next().filter(|o| !o.is_empty() && *o != "-") {
                out.insert(m.clone(), Track { owner: owner.to_string(), source: None });
            }
        } else if let (Some(s), Some(m)) = (line.strip_prefix("a=ssrc:"), &mid) {
            if let Some(source) = s.split(' ').next() {
                sources.entry(m.clone()).or_insert(source.to_string());
            }
        }
    }
    for (m, t) in &mut out {
        t.source = sources.remove(m);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_offer_tells_whose_track_it_is() {
        let offer = "v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:0\r\n\
                     m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:1\r\na=ssrc:77 cname:PA_x|TR_y\r\na=ssrc:77 label:TR_y\r\n\
                     a=msid:PA_x|TR_y TR_y\r\na=sendonly\r\n\
                     m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:2\r\na=msid:PA_z TR_w\r\n\
                     m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:3\r\na=inactive\r\n";
        let o = tracks(offer);
        assert_eq!(o["1"], Track { owner: "PA_x".into(), source: Some("77".into()) });
        assert_eq!(o["2"], Track { owner: "PA_z".into(), source: None });
        assert_eq!(o.len(), 2, "no owner without a track: {o:?}");
    }
}
