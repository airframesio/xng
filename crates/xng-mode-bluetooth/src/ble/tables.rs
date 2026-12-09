//! Small, hand-picked lookup tables of Bluetooth assigned numbers.
//!
//! These are a curated subset (the vendors and services that matter when
//! reading an advertising scan), not a copy of the Bluetooth SIG lists.
//! Values were checked against the SIG "Assigned Numbers" document and the
//! IEEE OUI registry; see PROVENANCE.md.

/// Company identifiers (manufacturer-specific data, AD type 0xFF).
const COMPANIES: &[(u16, &str)] = &[
    (0x0000, "Ericsson"),
    (0x0001, "Nokia"),
    (0x0002, "Intel"),
    (0x0006, "Microsoft"),
    (0x0008, "Motorola"),
    (0x000A, "Qualcomm"),
    (0x000D, "Texas Instruments"),
    (0x000F, "Broadcom"),
    (0x001D, "Qualcomm"),
    (0x0025, "NXP"),
    (0x0043, "Parrot"),
    (0x0046, "MediaTek"),
    (0x004C, "Apple"),
    (0x0055, "Plantronics"),
    (0x0057, "Harman"),
    (0x0059, "Nordic Semiconductor"),
    (0x005D, "Realtek"),
    (0x006B, "Polar"),
    (0x0075, "Samsung"),
    (0x0087, "Garmin"),
    (0x009E, "Bose"),
    (0x009F, "Suunto"),
    (0x00C4, "LG Electronics"),
    (0x00CC, "Beats"),
    (0x00D0, "Dexcom"),
    (0x00E0, "Google"),
    (0x0103, "Bang & Olufsen"),
    (0x012D, "Sony"),
    (0x0131, "Cypress"),
    (0x0157, "Huami"),
    (0x0171, "Amazon"),
    (0x018E, "Google"),
    (0x01AB, "Meta"),
    (0x01DA, "Logitech"),
    (0x01DD, "Philips"),
    (0x01FC, "Wahoo Fitness"),
    (0x0211, "Telink"),
    (0x022B, "Tesla"),
    (0x027D, "Huawei"),
    (0x02E1, "Victron Energy"),
    (0x02E5, "Espressif"),
    (0x02F2, "GoPro"),
    (0x02FF, "Silicon Labs"),
    (0x0304, "Oura"),
    (0x038F, "Xiaomi"),
    (0x03FF, "Withings"),
    (0x041E, "Dell"),
    (0x0494, "Sennheiser"),
    (0x0499, "Ruuvi"),
    (0x0553, "Nintendo"),
    (0x055D, "Valve"),
    (0x058E, "Meta"),
    (0x05A7, "Sonos"),
    (0x060F, "Signify"),
    (0x067C, "Tile"),
    (0x072F, "OnePlus"),
    (0x075A, "Harman"),
    (0x079A, "Oppo"),
    (0x07A2, "Roku"),
    (0x07D0, "Tuya"),
    (0x0837, "vivo"),
    (0x089A, "Teltonika"),
    (0x08AA, "DJI"),
    (0x08C3, "Chipolo"),
    (0x0958, "ZTE"),
    (0x09C6, "Honor"),
    (0x0BA9, "Shelly"),
    (0x0CC2, "Anker"),
    (0x0CCB, "Nothing"),
    (0x0D87, "Quectel"),
];

/// Name of a Bluetooth SIG company identifier, for the well-known ones.
pub fn company_name(id: u16) -> Option<&'static str> {
    COMPANIES.binary_search_by_key(&id, |e| e.0).ok().map(|i| COMPANIES[i].1)
}

/// 16-bit service and member UUIDs seen in advertising.
const UUID16: &[(u16, &str)] = &[
    (0x1800, "GAP"),
    (0x1801, "GATT"),
    (0x1802, "Immediate Alert"),
    (0x1803, "Link Loss"),
    (0x1804, "Tx Power"),
    (0x1805, "Current Time"),
    (0x1808, "Glucose"),
    (0x1809, "Health Thermometer"),
    (0x180A, "Device Information"),
    (0x180D, "Heart Rate"),
    (0x180F, "Battery"),
    (0x1810, "Blood Pressure"),
    (0x1812, "Human Interface Device"),
    (0x1814, "Running Speed and Cadence"),
    (0x1816, "Cycling Speed and Cadence"),
    (0x1818, "Cycling Power"),
    (0x1819, "Location and Navigation"),
    (0x181A, "Environmental Sensing"),
    (0x181C, "User Data"),
    (0x181D, "Weight Scale"),
    (0x181F, "Continuous Glucose Monitoring"),
    (0x1822, "Pulse Oximeter"),
    (0x1826, "Fitness Machine"),
    (0x1827, "Mesh Provisioning"),
    (0x1828, "Mesh Proxy"),
    (0x183A, "Insulin Delivery"),
    (0x1844, "Volume Control"),
    (0x1846, "Coordinated Set Identification"),
    (0x184E, "Audio Stream Control"),
    (0x184F, "Broadcast Audio Scan"),
    (0x1850, "Published Audio Capabilities"),
    (0x1851, "Basic Audio Announcement"),
    (0x1852, "Broadcast Audio Announcement"),
    (0x1853, "Common Audio"),
    (0x1854, "Hearing Access"),
    (0x1855, "Telephony and Media Audio"),
    (0x1856, "Public Broadcast Announcement"),
    (0x1857, "Electronic Shelf Label"),
    (0x1860, "Tire Pressure Monitoring System"),
    (0xFCB2, "Apple"),
    (0xFCD2, "Shelly (BTHome)"),
    (0xFCF1, "Google"),
    (0xFD44, "Apple"),
    (0xFD5A, "Samsung SmartTag"),
    (0xFD6F, "Exposure Notification"),
    (0xFD82, "Sony"),
    (0xFD84, "Tile"),
    (0xFD87, "Google"),
    (0xFDAB, "Xiaomi"),
    (0xFDF0, "Google"),
    (0xFE03, "Amazon"),
    (0xFE07, "Sonos"),
    (0xFE0F, "Signify (Philips Hue)"),
    (0xFE26, "Google"),
    (0xFE2C, "Google Fast Pair"),
    (0xFE50, "Google"),
    (0xFE59, "Nordic Secure DFU"),
    (0xFE61, "Logitech"),
    (0xFE78, "HP"),
    (0xFE95, "Xiaomi"),
    (0xFE9F, "Google"),
    (0xFEA0, "Google"),
    (0xFEAA, "Eddystone"),
    (0xFEBE, "Bose"),
    (0xFEEC, "Tile"),
    (0xFEED, "Tile"),
    (0xFEF3, "Google"),
    (0xFFFA, "ASTM Remote ID"),
];

/// Name of a 16-bit service / member / SDO UUID, for the well-known ones.
pub fn uuid16_name(uuid: u16) -> Option<&'static str> {
    UUID16.binary_search_by_key(&uuid, |e| e.0).ok().map(|i| UUID16[i].1)
}

/// The 16-bit UUID the ASTM F3411 Remote ID broadcast uses for service data.
pub const UUID_ASTM_REMOTE_ID: u16 = 0xFFFA;

/// IEEE OUIs (top three octets of a public address) of drone makers.
const DRONE_OUIS: &[([u8; 3], &str)] = &[
    ([0x00, 0x12, 0x1C], "Parrot"),
    ([0x00, 0x26, 0x7E], "Parrot"),
    ([0x04, 0xA8, 0x5A], "DJI"),
    ([0x0C, 0x9A, 0xE6], "DJI"),
    ([0x34, 0xD2, 0x62], "DJI"),
    ([0x38, 0x1D, 0x14], "Skydio"),
    ([0x48, 0x1C, 0xB9], "DJI"),
    ([0x4C, 0x43, 0xF6], "DJI"),
    ([0x58, 0xB8, 0x58], "DJI"),
    ([0x60, 0x60, 0x1F], "DJI"),
    ([0x84, 0x83, 0x19], "Zero Zero Robotics"),
    ([0x88, 0x29, 0x85], "DJI"),
    ([0x8C, 0x58, 0x23], "DJI"),
    ([0x90, 0x03, 0xB7], "Parrot"),
    ([0x90, 0x3A, 0xE6], "Parrot"),
    ([0xA0, 0x14, 0x3D], "Parrot"),
    ([0xA4, 0x51, 0x29], "XAG"),
    ([0xB0, 0x30, 0xC8], "Teal Drones"),
    ([0xE4, 0x7A, 0x2C], "DJI"),
];

/// Drone maker for a public address (display order), by OUI.
pub fn drone_oui(addr: &[u8; 6]) -> Option<&'static str> {
    let key = [addr[0], addr[1], addr[2]];
    DRONE_OUIS.binary_search_by_key(&key, |e| e.0).ok().map(|i| DRONE_OUIS[i].1)
}

/// GAP appearance category (the top ten bits of the appearance value).
pub fn appearance_category(appearance: u16) -> Option<&'static str> {
    Some(match appearance >> 6 {
        0x00 => "unknown",
        0x01 => "phone",
        0x02 => "computer",
        0x03 => "watch",
        0x04 => "clock",
        0x05 => "display",
        0x06 => "remote control",
        0x07 => "eye glasses",
        0x08 => "tag",
        0x09 => "keyring",
        0x0A => "media player",
        0x0B => "barcode scanner",
        0x0C => "thermometer",
        0x0D => "heart rate sensor",
        0x0E => "blood pressure",
        0x0F => "human interface device",
        0x10 => "glucose meter",
        0x11 => "running walking sensor",
        0x12 => "cycling",
        0x13 => "control device",
        0x14 => "network device",
        0x15 => "sensor",
        0x16 => "light fixtures",
        0x17 => "fan",
        0x18 => "hvac",
        0x21 => "audio sink",
        0x22 => "audio source",
        0x23 => "motorized vehicle",
        0x24 => "domestic appliance",
        0x25 => "wearable audio device",
        0x26 => "aircraft",
        0x27 => "av equipment",
        0x28 => "display equipment",
        0x29 => "hearing aid",
        0x2A => "gaming",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_sorted_for_binary_search() {
        assert!(COMPANIES.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(UUID16.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(DRONE_OUIS.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn lookups() {
        assert_eq!(company_name(0x004C), Some("Apple"));
        assert_eq!(company_name(0x08AA), Some("DJI"));
        assert_eq!(company_name(0xFFFF), None);
        assert_eq!(uuid16_name(0xFFFA), Some("ASTM Remote ID"));
        assert_eq!(uuid16_name(0xFEAA), Some("Eddystone"));
        assert_eq!(drone_oui(&[0x60, 0x60, 0x1F, 1, 2, 3]), Some("DJI"));
        assert_eq!(drone_oui(&[0x00, 0x11, 0x22, 1, 2, 3]), None);
        assert_eq!(appearance_category(0x0980), Some("aircraft"));
        assert_eq!(appearance_category(0x0040), Some("phone"));
    }
}
