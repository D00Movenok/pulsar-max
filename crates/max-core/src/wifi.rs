/// The dBm level from `iw dev wlan0 link`: the first line starting (after blanks/tabs) with
/// `signal:`, the integer or fractional number before ` dBm`.
pub fn rssi_dbm(link: &str) -> Option<f32> {
    link.lines()
        .find(|l| l.trim_start().starts_with("signal:"))
        .and_then(|l| {
            l.trim_start()
                .strip_prefix("signal:")?
                .trim()
                .strip_suffix(" dBm")?
                .parse()
                .ok()
        })
}

#[test]
fn signal_line_gives_dbm() {
    let link = "Connected to aa:bb (on wlan0)\n\tSSID: x\n\tfreq: 5640\n\tRX: 1 bytes\n\tsignal: -37 dBm\n\ttx bitrate: 866.7 MBit/s\n";
    assert_eq!(rssi_dbm(link), Some(-37.0));
    assert_eq!(
        rssi_dbm("Connected to aa (on wlan0)\n\tsignal: -52.00 dBm\n"),
        Some(-52.0)
    );
    assert_eq!(rssi_dbm("Not connected.\n"), None);
    assert_eq!(rssi_dbm(""), None);
}

#[test]
fn only_the_signal_line_counts() {
    let link = "Connected to aa (on wlan0)\n\ttx bitrate: 866.7 MBit/s\n\tsignal: -40 dBm\n";
    assert_eq!(rssi_dbm(link), Some(-40.0));
}
