//! H1 position reports behind a sublabel decode like the bare ones.

use xng_acars::decode;

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

#[test]
fn pos_behind_a_sublabel() {
    let bare = "POSN40589W073118,CESID,050728,80,PVD,052729,KENTE,M04,01313,257/TS050728,1231261EDC";
    let want = decode("H1", bare, true).position.expect("bare report");
    assert!(close(want.latitude, 40.0 + 58.9 / 60.0) && close(want.longitude, -(73.0 + 11.8 / 60.0)));
    for text in [format!("#M1B{bare}"), format!("#M1B/M1 {bare}")] {
        assert_eq!(decode("H1", &text, true).position, Some(want), "{text}");
    }
}

#[test]
fn star_pos_behind_a_sublabel_keeps_the_altitude_and_winds() {
    let bare = "*POS\r\n12310508N4105W07358340236078794M4730368";
    let want = decode("H1", bare, true);
    let got = decode("H1", &format!("#DFB{bare}"), true);
    let p = got.position.expect("position");
    assert!(close(p.latitude, 41.0 + 5.0 / 60.0) && close(p.longitude, -(73.0 + 58.0 / 60.0)));
    assert_eq!(got.position, want.position);
    assert!(got.met.is_some());
    assert_eq!(got.met, want.met);
}

#[test]
fn a_sublabel_alone_is_not_a_position() {
    assert!(decode("H1", "#M1BPOSRPT", true).position.is_none());
    assert!(decode("H1", "#DFB*POS bogus", true).position.is_none());
}
