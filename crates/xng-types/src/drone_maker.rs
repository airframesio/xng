//! Drones recognised by the name and address they announce.
//!
//! Many consumer drones (and their cameras) are ordinary Wi-Fi access
//! points: standard 802.11 in a 20 MHz channel, the same waveform as a home
//! router, so no signal-shape detector can tell them apart. What does is in
//! the beacon: the network name these products announce (`DISCO-012756`,
//! `Mambo_675393`, `CGO3P_721AB4`) and the vendor part of the BSSID.
//!
//! Some small ones (Parrot Mambo) are flown over a Bluetooth Low Energy
//! connection and advertise the same kind of name.
//!
//! [`identify`] matches a beacon's SSID and BSSID against a small table;
//! [`identify_name`] matches a Bluetooth device name against the same names.
//! A network name is something anyone can set, so a match is a sighting with
//! a confidence, not proof. Rows marked `seen` were checked against an
//! off-air beacon; the rest are the names and address blocks the makers are
//! publicly known to use and have not been checked here. See PROVENANCE.md.

/// A match of a beacon against the table.
#[derive(Debug, Clone, PartialEq)]
pub struct Maker {
    pub manufacturer: &'static str,
    /// Product or product line, when the network name gives it.
    pub model: Option<&'static str>,
    /// `ssid`, `oui`, `ssid+oui`, or `name` (Bluetooth device name).
    pub matched_by: &'static str,
    /// 0..1.
    pub confidence: f64,
}

struct SsidRow {
    prefix: &'static str,
    manufacturer: &'static str,
    model: &'static str,
    /// Checked against an off-air beacon.
    seen: bool,
}

const fn row(prefix: &'static str, manufacturer: &'static str, model: &'static str, seen: bool) -> SsidRow {
    SsidRow { prefix, manufacturer, model, seen }
}

/// Network-name prefixes, matched without regard to case.
const SSIDS: &[SsidRow] = &[
    // Seen off air (Tampere University recordings, doi:10.5281/zenodo.4264467).
    row("DISCO-", "Parrot", "Disco", true),
    row("Mambo_", "Parrot", "Mambo", true),
    row("CGO3P_", "Yuneec", "CGO3+ camera (Typhoon H)", true),
    // Publicly known, not checked here.
    row("Bebop2-", "Parrot", "Bebop 2", false),
    row("BebopDrone-", "Parrot", "Bebop", false),
    row("Anafi-", "Parrot", "Anafi", false),
    row("ardrone2_", "Parrot", "AR.Drone 2.0", false),
    row("ardrone_", "Parrot", "AR.Drone", false),
    row("Skycontroller", "Parrot", "Skycontroller", false),
    row("CGO3_", "Yuneec", "CGO3 camera", false),
    row("CGOET_", "Yuneec", "CGOET camera", false),
    // In the maker's quick start guide ("Tello-XXXXXX"); not seen off air.
    row("TELLO-", "Ryze / DJI", "Tello", false),
    row("Spark-", "DJI", "Spark", false),
    row("Mavic-", "DJI", "Mavic (Wi-Fi link)", false),
    row("PHANTOM3_", "DJI", "Phantom 3 (Wi-Fi link)", false),
    row("Skydio", "Skydio", "Skydio", false),
];

/// IEEE address blocks (MA-L) registered to drone makers, checked against
/// the IEEE registry file `oui.txt` on 2026-12-12 (PARROT SA, SZ DJI
/// TECHNOLOGY CO.,LTD, Skydio Inc.). DJI's gimbal and camera subsidiaries
/// are left out. Parrot also built car kits and headphones, so a block
/// alone is weak evidence.
const OUIS: &[([u8; 3], &str)] = &[
    ([0xa0, 0x14, 0x3d], "Parrot"),
    ([0x90, 0x03, 0xb7], "Parrot"),
    ([0x90, 0x3a, 0xe6], "Parrot"),
    ([0x00, 0x12, 0x1c], "Parrot"),
    ([0x00, 0x26, 0x7e], "Parrot"),
    ([0x60, 0x60, 0x1f], "DJI"),
    ([0x34, 0xd2, 0x62], "DJI"),
    ([0x48, 0x1c, 0xb9], "DJI"),
    ([0x04, 0xa8, 0x5a], "DJI"),
    ([0x0c, 0x9a, 0xe6], "DJI"),
    ([0x4c, 0x43, 0xf6], "DJI"),
    ([0x58, 0xb8, 0x58], "DJI"),
    ([0x88, 0x29, 0x85], "DJI"),
    ([0x8c, 0x58, 0x23], "DJI"),
    ([0xe4, 0x7a, 0x2c], "DJI"),
    ([0x38, 0x1d, 0x14], "Skydio"),
];

fn by_name(name: &str) -> Option<&'static SsidRow> {
    SSIDS.iter().find(|r| {
        name.len() >= r.prefix.len()
            && name.is_char_boundary(r.prefix.len())
            && name[..r.prefix.len()].eq_ignore_ascii_case(r.prefix)
    })
}

/// Who built the Bluetooth device advertising this name, if the name is one
/// a drone maker uses. Bluetooth LE addresses are usually random, so the
/// name is the only evidence.
pub fn identify_name(name: &str) -> Option<Maker> {
    by_name(name).map(|r| Maker {
        manufacturer: r.manufacturer,
        model: Some(r.model),
        matched_by: "name",
        confidence: if r.seen { 0.8 } else { 0.65 },
    })
}

/// Who built the access point with this SSID and BSSID, if it is a drone
/// maker the table knows.
pub fn identify(ssid: Option<&str>, bssid: &[u8; 6]) -> Option<Maker> {
    // A locally administered address is random; its first bytes name nobody.
    let oui = if bssid[0] & 0x02 == 0 {
        OUIS.iter().find(|(o, _)| o == &bssid[..3]).map(|(_, m)| *m)
    } else {
        None
    };
    let by_ssid = ssid.and_then(by_name);
    match (by_ssid, oui) {
        (Some(r), Some(m)) if r.manufacturer.contains(m) => Some(Maker {
            manufacturer: r.manufacturer,
            model: Some(r.model),
            matched_by: "ssid+oui",
            confidence: 0.95,
        }),
        (Some(r), _) => Some(Maker {
            manufacturer: r.manufacturer,
            model: Some(r.model),
            matched_by: "ssid",
            confidence: if r.seen { 0.8 } else { 0.65 },
        }),
        (None, Some(m)) => Some(Maker { manufacturer: m, model: None, matched_by: "oui", confidence: 0.5 }),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_blocks() {
        let parrot = [0xa0, 0x14, 0x3d, 0xc7, 0x52, 0x95];
        let other = [0x84, 0x20, 0x96, 0x90, 0xd2, 0x1b];
        let m = identify(Some("DISCO-012756"), &parrot).unwrap();
        assert_eq!((m.manufacturer, m.model, m.matched_by), ("Parrot", Some("Disco"), "ssid+oui"));
        let m = identify(Some("mambo_675393"), &other).unwrap();
        assert_eq!((m.manufacturer, m.matched_by), ("Parrot", "ssid"));
        let m = identify(Some("HomeNet"), &parrot).unwrap();
        assert_eq!((m.model, m.matched_by, m.confidence), (None, "oui", 0.5));
        assert_eq!(identify(Some("HomeNet"), &other), None);
        assert_eq!(identify(None, &other), None);
        // A random (locally administered) address is not looked up.
        assert_eq!(identify(None, &[0xa2, 0x14, 0x3d, 1, 2, 3]), None);
        let m = identify_name("Mambo_675393").unwrap();
        assert_eq!((m.manufacturer, m.model, m.matched_by), ("Parrot", Some("Mambo"), "name"));
        assert_eq!(identify_name("Pixel Buds"), None);
        // A short or non-ASCII name must not panic.
        assert_eq!(identify(Some("é"), &other), None);
    }
}
