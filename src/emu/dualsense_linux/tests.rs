use super::*;
use crate::hid::enumerate::is_registered_virtual_serial;

fn responder() -> (DualSenseResponder, FeedbackMailbox) {
    let feedback: FeedbackMailbox = Arc::new(Mutex::new(None));
    let cfg = VirtualDualSenseConfig::default();
    (
        DualSenseResponder::new(&cfg, cfg.virtual_mac, Arc::clone(&feedback)),
        feedback,
    )
}

fn output_report(flag0: u8, flag1: u8) -> [u8; 63] {
    let mut rep = [0u8; 63];
    rep[0] = DS_OUTPUT_REPORT_USB;
    rep[1] = flag0;
    rep[2] = flag1;
    rep[3] = 0x11; // small (right) motor
    rep[4] = 0xEE; // large (left) motor
    rep[11] = 0x21; // right trigger mode
    rep[44] = 0x04; // player LEDs
    rep[45..48].copy_from_slice(&[1, 2, 3]);
    rep
}

#[test]
fn feature_reports_answer_probe_requests() {
    let (mut r, _) = responder();
    let cal = r.get_report(0x05, UHID_FEATURE_REPORT).unwrap();
    assert_eq!((cal.len(), cal[0]), (41, 0x05));
    let pairing = r.get_report(0x09, UHID_FEATURE_REPORT).unwrap();
    assert_eq!((pairing.len(), pairing[0]), (20, 0x09));
    assert_eq!(&pairing[1..7], &[0x01, 0x00, 0x4D, 0x53, 0x44, 0x02]);
    let fw = r.get_report(0x20, UHID_FEATURE_REPORT).unwrap();
    assert_eq!((fw.len(), fw[0]), (64, 0x20));
    assert_eq!(r.get_report(0x22, UHID_FEATURE_REPORT), Err(ERR_EIO));
    assert_eq!(r.get_report(0x05, UHID_OUTPUT_REPORT), Err(ERR_EIO));
    let input = r.get_report(0x01, UHID_INPUT_REPORT).unwrap();
    assert_eq!(
        (input.len(), input[0], input[1], input[8]),
        (64, 0x01, 0x80, 0x08)
    );
}

#[test]
fn calibration_override_is_forwarded() {
    let mut raw = build_calibration_feature_05(None);
    raw[1] = 7; // non-zero pitch bias
    let cfg = VirtualDualSenseConfig {
        raw_calibration_05: Some(raw),
        ..Default::default()
    };
    let mut r = DualSenseResponder::new(&cfg, cfg.virtual_mac, Arc::new(Mutex::new(None)));
    assert_eq!(
        r.get_report(0x05, UHID_FEATURE_REPORT).unwrap(),
        raw.to_vec()
    );
}

#[test]
fn output_reports_merge_like_windows_slot() {
    let (mut r, feedback) = responder();
    // Rumble only, then triggers + LEDs: both must survive until polled.
    r.output(UHID_OUTPUT_REPORT, &output_report(0x03, 0x00));
    r.output(UHID_OUTPUT_REPORT, &output_report(0x04, 0x14));
    let fb = feedback.lock().take().unwrap();
    assert_eq!(fb.rumble, Some((0xEE, 0x11)));
    assert_eq!(fb.right_trigger_raw.map(|t| t[0]), Some(0x21));
    assert_eq!(fb.lightbar_rgb, Some([1, 2, 3]));
    assert_eq!(fb.player_leds, Some(0x04));
    assert!(feedback.lock().is_none());

    // Malformed / foreign reports are ignored.
    r.output(UHID_OUTPUT_REPORT, &[0x02, 0x03]);
    r.output(UHID_OUTPUT_REPORT, &[0x31; 78]);
    assert!(feedback.lock().is_none());

    // SET_REPORT(output 0x02) with and without the report ID prefix.
    assert_eq!(
        r.set_report(0x02, UHID_OUTPUT_REPORT, &output_report(0x01, 0)),
        0
    );
    assert_eq!(feedback.lock().take().unwrap().rumble, Some((0xEE, 0x11)));
    assert_eq!(
        r.set_report(0x02, UHID_OUTPUT_REPORT, &output_report(0x01, 0)[1..]),
        0
    );
    assert_eq!(feedback.lock().take().unwrap().rumble, Some((0xEE, 0x11)));
    assert_eq!(r.set_report(0x08, UHID_FEATURE_REPORT, &[0x08, 0]), 0);
    assert!(feedback.lock().is_none());
}

#[test]
fn probe_time_led_defaults_are_not_forwarded() {
    let (mut r, feedback) = responder();
    r.started();
    // hid-playstation's probe: blue lightbar + player LED.
    r.output(UHID_OUTPUT_REPORT, &output_report(0x00, 0x14));
    assert!(feedback.lock().is_none());
    // Rumble is never suppressed.
    r.output(UHID_OUTPUT_REPORT, &output_report(0x03, 0x14));
    let fb = feedback.lock().take().unwrap();
    assert_eq!(
        (fb.rumble, fb.lightbar_rgb, fb.player_leds),
        (Some((0xEE, 0x11)), None, None)
    );
    // After the settle window, LEDs flow through.
    r.started_at = Some(Instant::now() - PROBE_LED_SETTLE);
    r.output(UHID_OUTPUT_REPORT, &output_report(0x00, 0x14));
    assert_eq!(
        feedback.lock().take().unwrap().lightbar_rgb,
        Some([1, 2, 3])
    );
}

#[test]
fn mac_reservations_are_unique_and_released() {
    let base = [0x02, 0x44, 0x53, 0x4D, 0xAB, 0xFF];
    let a = MacReservation::reserve(base);
    let b = MacReservation::reserve(base);
    assert_eq!(a.mac(), base);
    assert_eq!(b.mac(), [0x02, 0x44, 0x53, 0x4D, 0xAC, 0x00]);
    assert_eq!(a.kernel_uniq(), "02:44:53:4d:ab:ff");
    drop(a);
    let c = MacReservation::reserve(base);
    assert_eq!(c.mac(), base);
}

#[test]
fn spawn_fails_cleanly_without_registrations_when_unavailable() {
    if is_usbip_win2_installed() {
        return; // covered by the live tests
    }
    let serial = format!("{VIRTUAL_SERIAL_PREFIX}-TEST-NOUHID");
    let cfg = VirtualDualSenseConfig {
        serial_tag: serial.clone(),
        ..Default::default()
    };
    assert!(UsbipDualSenseTarget::spawn(cfg).is_err());
    assert!(!is_registered_virtual_serial(&serial));
}
