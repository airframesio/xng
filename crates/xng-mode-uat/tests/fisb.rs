//! FIS-B graphical products on real uplink frames (`tests/data/`).
//!
//! NEXRAD is compared line for line with dump978's legacy `extract_nexrad`
//! run on the same frames. The text/graphic overlay records have no
//! reference decoder output here (fisb-decode was read, not run); they are
//! checked against facts the frames themselves state twice: a SIGMET's
//! polygon against the fixes its own text names, a NOTAM's point against
//! the airport it is filed for.

use xng_mode_uat::fisb::{decode_nexrad, OverlayVertex};
use xng_mode_uat::{FisbProduct, UatUplink};

const FRAMES: &str = include_str!("data/uat_frames.txt");
const NEXRAD_ORACLE: &str = include_str!("data/nexrad_extract_nexrad.txt");

fn uplinks() -> Vec<UatUplink> {
    FRAMES
        .lines()
        .filter(|l| l.starts_with('+'))
        .map(|l| {
            let hex = l[1..].trim_end_matches(';');
            let bytes: Vec<u8> = (0..hex.len() / 2)
                .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
                .collect();
            UatUplink::decode(&bytes).expect("uplink decodes")
        })
        .collect()
}

fn products() -> Vec<FisbProduct> {
    uplinks()
        .into_iter()
        .flat_map(|u| u.info_frames.into_iter().filter_map(|f| f.fisb))
        .collect()
}

#[test]
fn nexrad_equals_dump978_extract_nexrad() {
    let mut lines = Vec::new();
    for p in products() {
        let Some(n) = &p.nexrad else { continue };
        for b in &n.blocks {
            let west = if b.west < 0.0 { b.west + 360.0 } else { b.west };
            let fill = n.fill.to_string().repeat(128);
            lines.push(format!(
                "NEXRAD {} {:02}:{:02} {} {:.0} {:.0} {:.0} {:.0} {}",
                if n.coverage == "conus" {
                    "CONUS"
                } else {
                    "Regional"
                },
                p.time.hours,
                p.time.minutes,
                n.scale,
                b.north * 60.0,
                west * 60.0,
                b.height * 60.0,
                b.width * 60.0,
                b.bins.as_deref().unwrap_or(&fill)
            ));
        }
    }
    let oracle: Vec<&str> = NEXRAD_ORACLE.lines().collect();
    assert_eq!(oracle.len(), 65);
    assert_eq!(lines, oracle);
}

#[test]
fn nexrad_run_length_block() {
    // No run-length block is in the sample (clear weather), so this one is
    // built by hand from the layout in extract_nexrad.c: block 2 at scale
    // 0, 100 bins of 0, 20 of 3, 8 of 5 (run − 1 in the high five bits).
    let data = [
        0x80,
        0x00,
        0x02,
        (31 << 3),
        (31 << 3),
        (31 << 3),
        (3 << 3),
        (19 << 3) | 3,
        (7 << 3) | 5,
    ];
    let n = decode_nexrad(63, &data).expect("decodes");
    assert!(n.rle);
    assert_eq!(n.blocks.len(), 1);
    let b = &n.blocks[0];
    let bins = b.bins.as_ref().unwrap();
    assert_eq!(bins.len(), 128);
    assert_eq!(&bins[98..102], "0033");
    assert_eq!(&bins[118..122], "3355");
    // Block 2: third block east of the prime meridian on the equator ring.
    assert!((b.west - 1.6).abs() < 1e-9 && (b.north - 4.0 / 60.0).abs() < 1e-9);
    // A block whose runs do not add up to 128 bins is refused.
    assert!(decode_nexrad(63, &data[..8]).is_none());
}

#[test]
fn sigmet_polygon_agrees_with_its_text() {
    let all = products();
    let text = all
        .iter()
        .filter(|p| p.product_id == 12)
        .filter_map(|p| p.overlay.as_ref())
        .find_map(|o| o.text_records.first())
        .expect("SIGMET text record");
    let body = text.text.as_ref().unwrap();
    assert!(body.starts_with("SIGMET KSFO 240223 SIGMET NOVEMBER 1 VALID UNTIL 240623"));
    assert!(body.contains("FROM 60NNE LAX TO 20S HEC"));
    assert_eq!((text.report_number, text.report_year), (408, 15));

    let shape = all
        .iter()
        .filter(|p| p.product_id == 12)
        .filter_map(|p| p.overlay.as_ref())
        .find_map(|o| o.graphic_records.first())
        .expect("SIGMET graphic record");
    assert_eq!((shape.report_number, shape.report_year), (408, 15));
    assert_eq!(shape.geometry, "polygon");
    assert_eq!(shape.altitude_reference, Some("msl"));
    let start = shape.start.as_ref().unwrap();
    assert_eq!((start.day, start.hour, start.minute), (Some(24), 2, 23));
    let stop = shape.stop.as_ref().unwrap();
    assert_eq!((stop.day, stop.hour, stop.minute), (Some(24), 6, 23));
    // "FROM 60NNE LAX": LAX VORTAC is 33.933N 118.432W; 60 NM north-north-
    // east of it is about 34.8N 117.9W. "BLW 100" is the 10,000 ft top.
    let OverlayVertex::Point {
        lat,
        lon,
        altitude_ft,
    } = shape.vertices[0]
    else {
        panic!("polygon vertex")
    };
    assert!(
        (lat - 34.82).abs() < 0.05 && (lon + 117.87).abs() < 0.05,
        "{lat} {lon}"
    );
    assert_eq!(altitude_ft, 10_000);
    // The ring closes on its first vertex ("... TO 60NNE LAX").
    assert_eq!(shape.vertices.first(), shape.vertices.last());
}

#[test]
fn notam_point_is_at_its_airport() {
    let all = products();
    let rec = all
        .iter()
        .filter(|p| p.product_id == 8)
        .filter_map(|p| p.overlay.as_ref())
        .filter(|o| o.location == "KSCK")
        .find_map(|o| o.graphic_records.first())
        .expect("KSCK NOTAM graphic record");
    assert_eq!(rec.geometry, "point");
    assert_eq!(rec.label.as_deref(), Some("KSCK"));
    // Stockton Metropolitan: 37.894N 121.238W.
    let OverlayVertex::Point { lat, lon, .. } = rec.vertices[0] else {
        panic!("point")
    };
    assert!(
        (lat - 37.894).abs() < 0.01 && (lon + 121.238).abs() < 0.01,
        "{lat} {lon}"
    );

    let text = all
        .iter()
        .filter(|p| p.product_id == 8)
        .filter_map(|p| p.overlay.as_ref())
        .filter(|o| o.location == "KLHM")
        .find_map(|o| o.text_records.first())
        .expect("KLHM NOTAM text");
    assert_eq!(
        text.text.as_deref(),
        Some("NOTAM-D KLHM.01/124 230125Z !RIU 01/124 LHM RWY 15 PAPI OUT OF SERVICE 1501230125-1501300122")
    );
}

#[test]
fn sua_text_record() {
    let all = products();
    let texts: Vec<&str> = all
        .iter()
        .filter(|p| p.product_id == 13)
        .filter_map(|p| p.overlay.as_ref())
        .flat_map(|o| o.text_records.iter())
        .filter_map(|t| t.text.as_deref())
        .collect();
    assert!(!texts.is_empty());
    assert!(texts.iter().all(|t| t.starts_with("SUA ")), "{texts:?}");
}

#[test]
fn segmented_apdus_carry_their_place_in_the_file() {
    let segs: Vec<_> = products()
        .into_iter()
        .filter_map(|p| p.segment.map(|s| (p.product_id, s, p.overlay.is_some())))
        .collect();
    assert_eq!(segs.len(), 3);
    for (i, (product_id, s, decoded)) in segs.iter().enumerate() {
        assert_eq!(*product_id, 8);
        assert_eq!((s.product_file_id, s.product_file_length), (739, 3));
        assert_eq!(s.apdu_number as usize, i + 1);
        assert!(!decoded, "a single segment is not decoded on its own");
    }
}

#[test]
fn service_status_names_the_client_aircraft() {
    let entries: Vec<_> = uplinks()
        .into_iter()
        .flat_map(|u| u.info_frames.into_iter().flat_map(|f| f.service_status))
        .collect();
    assert!(!entries.is_empty());
    // The receiving aircraft of the sample, the same address its own
    // downlinks carry.
    assert!(entries.iter().all(|e| e.address == "a66ef1"));
}
