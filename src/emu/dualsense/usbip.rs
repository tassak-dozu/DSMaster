//! Clean-room Rust USB/IP v1.1.1 (`0x0111`) loopback server for Virtual DualSense emulation.
//!
//! Speaks the open USB/IP v1.1.1 wire protocol over `127.0.0.1` (`TCP_NODELAY`) so a
//! user-installed `vadimgrn/usbip-win2` UDE driver can attach DSMaster's virtual DualSense
//! device cleanly without any custom kernel driver.

use std::collections::{HashMap, VecDeque};
use std::io::{self, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, TryRecvError, select_biased, unbounded};
use parking_lot::Mutex;
use tracing::{debug, trace, warn};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, GetCurrentThread,
    SetEvent, SetThreadPriority, SetWaitableTimerEx, THREAD_PRIORITY_HIGHEST, TIMER_ALL_ACCESS,
    WaitForMultipleObjects, WaitForSingleObject,
};
use windows::Win32::System::WindowsProgramming::QueryInterruptTime;

use super::driver::DEFAULT_USBIP_PORT;
use crate::emu::audio_device::{SharedAudioBridge, db_q8_to_linear};
use crate::emu::mapping::merge_parsed_output;
use crate::protocol::constants::{
    DS_FEATURE_REPORT_CALIBRATION, DS_INPUT_REPORT_USB_SIZE, DS_OUTPUT_REPORT_USB,
    DS_OUTPUT_REPORT_USB_MIN_SIZE, DUALSENSE_PID, FEATURE_REPORT_FIRMWARE_ID,
    FEATURE_REPORT_PAIRING_ID, SONY_VID, VIRTUAL_SERIAL_PREFIX,
};
use crate::protocol::descriptors::{
    CONFIG_DESCRIPTOR, DEVICE_DESCRIPTOR, HID_DESCRIPTOR, HID_REPORT_DESCRIPTOR,
    build_string_descriptor,
};
use crate::protocol::features::{
    build_calibration_feature_05, build_firmware_feature_20, build_pairing_feature_09,
};
use crate::protocol::input::{BatteryStatus, DPad, RawInputState, encode_usb_input_report};
use crate::protocol::output::{ParsedOutputReport, parse_usb_output_report};

pub const USBIP_VERSION: u16 = 0x0111;

pub const OP_REQ_DEVLIST: u16 = 0x8005;
pub const OP_REP_DEVLIST: u16 = 0x0005;
pub const OP_REQ_IMPORT: u16 = 0x8003;
pub const OP_REP_IMPORT: u16 = 0x0003;

pub const USBIP_CMD_SUBMIT: u32 = 0x0000_0001;
pub const USBIP_CMD_UNLINK: u32 = 0x0000_0002;
pub const USBIP_RET_SUBMIT: u32 = 0x0000_0003;
pub const USBIP_RET_UNLINK: u32 = 0x0000_0004;

pub const USBIP_DIR_OUT: u32 = 0;
pub const USBIP_DIR_IN: u32 = 1;

/// USB 2.0 Full Speed (12 Mbps, 64-byte interrupt packets).
pub const USB_SPEED_FULL: u32 = 2;

const EP_ISO_OUT: u32 = 1;
const EP_ISO_IN: u32 = 2;
const EP_INTERRUPT_IN: u32 = 4;
const EP_INTERRUPT_OUT: u32 = 3;

const ERR_EPIPE: i32 = -32;
const ERR_ECONNRESET: i32 = -104;

const USBIP_HEADER_SIZE: usize = 48;
const MAX_OUT_TRANSFER_BYTES: usize = 65_536;
const MAX_ISO_PACKETS: usize = 128;
const ISO_MIN_COMPLETION_LEAD: Duration = Duration::from_millis(2);

#[inline]
fn current_usb_frame_ms() -> u32 {
    // Matches usbip2_filter.sys v0.9.8.1 QueryBusTime: KeQueryInterruptTime() / 10_000 (1 ms frames).
    (unsafe { QueryInterruptTime() } / 10_000) as u32
}

/// Computes the next ISO URB completion deadline and 1 ms USB `start_frame` while keeping
/// pipelined URBs phase-locked to exact 1.000 ms/packet (48,000 Hz) without burst-completing
/// late URBs in the past or < 2 ms after arrival.
fn schedule_iso_urb(
    clock: &mut Instant,
    frame_cursor: &mut Option<u32>,
    now: Instant,
    now_frame: u32,
    incoming_start_frame: u32,
    packet_count: usize,
) -> (Instant, u32) {
    let dur = Duration::from_millis(packet_count as u64);
    let min_due = now + ISO_MIN_COMPLETION_LEAD.min(dur);
    let next = *clock + dur;
    let reset = next <= now;
    if reset {
        *clock = now + dur;
    } else if next < min_due {
        *clock = min_due;
    } else {
        *clock = next;
    }

    let start_frame = if incoming_start_frame != 0 {
        incoming_start_frame
    } else if reset || frame_cursor.is_none() {
        now_frame
    } else {
        frame_cursor.unwrap()
    };
    *frame_cursor = Some(start_frame.wrapping_add(packet_count as u32));
    (*clock, start_frame)
}

#[cfg(test)]
fn schedule_iso_due(clock: &mut Instant, now: Instant, packet_count: usize) -> Instant {
    let mut cursor = None;
    schedule_iso_urb(clock, &mut cursor, now, 0, 0, packet_count).0
}

/// Configuration for a single virtual DualSense USB device slot.
#[derive(Debug, Clone)]
pub struct VirtualDualSenseConfig {
    /// Optional raw 41-byte `0x05` IMU calibration cloned from the physical DualSense.
    pub raw_calibration_05: Option<[u8; 41]>,
    /// Virtual Bluetooth MAC address (MSB-first) returned in Feature Report `0x09`.
    pub virtual_mac: [u8; 6],
    /// USB string serial number (must carry `VIRTUAL_SERIAL_PREFIX` for self-exclusion).
    pub serial_tag: String,
    /// Optional shared Bluetooth audio bridge wired to the composite UAC 1.0 audio interfaces
    /// (`MI_00..MI_02`) so Windows sees only one DualSense audio device on Bluetooth.
    pub audio_bridge: Option<Arc<SharedAudioBridge>>,
}

impl Default for VirtualDualSenseConfig {
    fn default() -> Self {
        Self {
            raw_calibration_05: None,
            // Locally-administered unicast MAC ("DSM\0\x01").
            virtual_mac: [0x02, 0x44, 0x53, 0x4D, 0x00, 0x01],
            serial_tag: format!("{VIRTUAL_SERIAL_PREFIX}-01"),
            audio_bridge: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PendingInUrb {
    seqnum: u32,
    max_len: usize,
}

struct InPipeState {
    report: [u8; DS_INPUT_REPORT_USB_SIZE],
    generation: u64,
    last_sent_gen: u64,
    pending: VecDeque<PendingInUrb>,
}

#[derive(Debug, Clone, Copy)]
struct IsoPacketDesc {
    offset: u32,
    length: u32,
    actual_length: u32,
    status: u32,
}

impl IsoPacketDesc {
    fn from_be_bytes(b: &[u8]) -> Self {
        Self {
            offset: u32::from_be_bytes([b[0], b[1], b[2], b[3]]),
            length: u32::from_be_bytes([b[4], b[5], b[6], b[7]]),
            actual_length: u32::from_be_bytes([b[8], b[9], b[10], b[11]]),
            status: u32::from_be_bytes([b[12], b[13], b[14], b[15]]),
        }
    }

    fn write_be_bytes(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.offset.to_be_bytes());
        out.extend_from_slice(&self.length.to_be_bytes());
        out.extend_from_slice(&self.actual_length.to_be_bytes());
        out.extend_from_slice(&self.status.to_be_bytes());
    }
}

struct PendingIsoUrb {
    seqnum: u32,
    start_frame: u32,
    due: Instant,
    packets: Vec<IsoPacketDesc>,
}

struct ControlState {
    configuration: u8,
    alt_settings: [u8; 4],
    idle_rate: u8,
    protocol: u8,
    spk_mute: bool,
    spk_vol_q8: [i16; 4],
    mic_mute: bool,
    mic_vol_q8: [i16; 2],
    sample_rate: u32,
}

impl Default for ControlState {
    fn default() -> Self {
        Self {
            configuration: 1,
            alt_settings: [0; 4],
            idle_rate: 0,
            protocol: 1, // Report protocol
            spk_mute: false,
            spk_vol_q8: [0; 4],
            mic_mute: false,
            mic_vol_q8: [0; 2],
            sample_rate: 48_000,
        }
    }
}

/// Builds a valid centered 64-byte USB Input Report `0x01` for initial enumeration.
fn neutral_usb_input_report() -> [u8; DS_INPUT_REPORT_USB_SIZE] {
    let neutral = RawInputState {
        left_x: 0x80,
        left_y: 0x80,
        right_x: 0x80,
        right_y: 0x80,
        dpad: DPad::Center,
        battery_percent: 100,
        battery_status: BatteryStatus::Full,
        ..Default::default()
    };
    let mut buf = [0u8; DS_INPUT_REPORT_USB_SIZE];
    encode_usb_input_report(&neutral, &mut buf);
    buf
}

enum TxFrame {
    SmallSubmit {
        seqnum: u32,
        status: i32,
        actual_length: u32,
        payload_len: usize,
        payload: [u8; DS_INPUT_REPORT_USB_SIZE],
    },
    LargeSubmit {
        seqnum: u32,
        status: i32,
        actual_length: u32,
        payload: Vec<u8>,
    },
    IsoSubmit {
        seqnum: u32,
        status: i32,
        actual_length: u32,
        start_frame: u32,
        payload: Vec<u8>,
        packets: Vec<IsoPacketDesc>,
    },
    Unlink {
        seqnum: u32,
        status: i32,
    },
}

#[derive(Clone)]
struct SlotTx {
    other: Sender<TxFrame>,
}

/// Handle to one exported Virtual DualSense slot inside a [`UsbipServer`].
pub struct VirtualDualSenseSlot {
    bus_id: String,
    busnum: u32,
    devnum: u32,
    #[allow(dead_code)]
    dev_id: u32,
    config: VirtualDualSenseConfig,
    in_pipe: Mutex<InPipeState>,
    iso_out_pending: Mutex<VecDeque<PendingIsoUrb>>,
    iso_in_pending: Mutex<VecDeque<PendingIsoUrb>>,
    feedback: Mutex<Option<ParsedOutputReport>>,
    control: Mutex<ControlState>,
    tx: Mutex<Option<SlotTx>>,
    shutdown_stream: Mutex<Option<TcpStream>>,
    imported: AtomicBool,
}

impl VirtualDualSenseSlot {
    fn new(slot_index: u32, config: VirtualDualSenseConfig) -> Self {
        let busnum = 1u32;
        let devnum = slot_index + 1;
        let dev_id = (busnum << 16) | (devnum & 0xFFFF);
        let bus_id = format!("{busnum}-{devnum}");

        Self {
            bus_id,
            busnum,
            devnum,
            dev_id,
            config,
            in_pipe: Mutex::new(InPipeState {
                report: neutral_usb_input_report(),
                generation: 1,
                last_sent_gen: 0,
                pending: VecDeque::with_capacity(8),
            }),
            iso_out_pending: Mutex::new(VecDeque::with_capacity(32)),
            iso_in_pending: Mutex::new(VecDeque::with_capacity(32)),
            feedback: Mutex::new(None),
            control: Mutex::new(ControlState::default()),
            tx: Mutex::new(None),
            shutdown_stream: Mutex::new(None),
            imported: AtomicBool::new(false),
        }
    }

    /// USB/IP bus identifier (e.g. `"1-1"`).
    pub fn bus_id(&self) -> &str {
        &self.bus_id
    }

    /// USB/IP device identifier (`(busnum << 16) | devnum`, e.g. `0x0001_0001`).
    #[allow(dead_code)]
    pub fn dev_id(&self) -> u32 {
        self.dev_id
    }

    /// Serial string configured for this virtual DualSense slot.
    #[allow(dead_code)]
    pub fn serial_tag(&self) -> &str {
        &self.config.serial_tag
    }

    /// Returns `true` if a USB/IP client is currently attached to this slot.
    #[allow(dead_code)]
    pub fn is_imported(&self) -> bool {
        self.imported.load(Ordering::Acquire)
    }

    /// Updates the latest 64-byte USB Input Report `0x01` and immediately completes
    /// a pending Interrupt IN URB if the host already has one in flight.
    pub fn submit_report(&self, report: &[u8; DS_INPUT_REPORT_USB_SIZE]) {
        let maybe_urb = {
            let mut pipe = self.in_pipe.lock();
            pipe.report = *report;
            pipe.generation = pipe.generation.wrapping_add(1);
            if let Some(urb) = pipe.pending.pop_front() {
                pipe.last_sent_gen = pipe.generation;
                Some((urb, pipe.report))
            } else {
                None
            }
        };

        if let Some((urb, payload)) = maybe_urb {
            let send_len = urb.max_len.min(payload.len());
            let tx_opt = self.tx.lock().as_ref().map(|t| t.other.clone());
            if let Some(tx) = tx_opt {
                if tx
                    .send(TxFrame::SmallSubmit {
                        seqnum: urb.seqnum,
                        status: 0,
                        actual_length: send_len as u32,
                        payload_len: send_len,
                        payload,
                    })
                    .is_err()
                {
                    trace!(bus_id = %self.bus_id, "failed to enqueue interrupt IN report");
                    self.disconnect_client();
                }
            }
        }
    }

    fn send_other(&self, frame: TxFrame) -> io::Result<()> {
        let tx = self
            .tx
            .lock()
            .as_ref()
            .map(|t| t.other.clone())
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "slot writer disconnected"))?;
        tx.send(frame)
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "slot writer closed"))
    }

    /// Drains and returns the coalesced host feedback state (rumble, lightbar, player LEDs,
    /// adaptive triggers), or `None` if no new host output reports arrived since the last poll.
    pub fn poll_feedback(&self) -> Option<ParsedOutputReport> {
        self.feedback.lock().take()
    }

    /// Actively terminates any imported client socket for this slot and clears pending URBs.
    pub fn disconnect_client(&self) {
        self.imported.store(false, Ordering::Release);
        self.tx.lock().take();
        self.in_pipe.lock().pending.clear();
        self.iso_out_pending.lock().clear();
        self.iso_in_pending.lock().clear();
        if let Some(br) = self.config.audio_bridge.as_ref() {
            br.speaker_endpoint_open.store(false, Ordering::Release);
            br.clear_speaker();
            br.mic_endpoint_open.store(false, Ordering::Release);
        }
        if let Some(stream) = self.shutdown_stream.lock().take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    fn encode_usbip_device_record(&self, out: &mut Vec<u8>) {
        // usbip_usb_device is exactly 312 bytes in big-endian wire format.
        let mut path = [0u8; 256];
        let path_str = format!("/sys/devices/dsmaster/usb{}/{}", self.busnum, self.bus_id);
        let path_bytes = path_str.as_bytes();
        let copy_path = path_bytes.len().min(path.len() - 1);
        path[..copy_path].copy_from_slice(&path_bytes[..copy_path]);
        out.extend_from_slice(&path);

        let mut busid = [0u8; 32];
        let bus_bytes = self.bus_id.as_bytes();
        let copy_bus = bus_bytes.len().min(busid.len() - 1);
        busid[..copy_bus].copy_from_slice(&bus_bytes[..copy_bus]);
        out.extend_from_slice(&busid);

        out.extend_from_slice(&self.busnum.to_be_bytes());
        out.extend_from_slice(&self.devnum.to_be_bytes());
        out.extend_from_slice(&USB_SPEED_FULL.to_be_bytes());
        out.extend_from_slice(&SONY_VID.to_be_bytes());
        out.extend_from_slice(&DUALSENSE_PID.to_be_bytes());
        out.extend_from_slice(&0x0100u16.to_be_bytes()); // bcdDevice 1.00
        out.push(0x00); // bDeviceClass (per-interface)
        out.push(0x00); // bDeviceSubClass
        out.push(0x00); // bDeviceProtocol
        out.push(1); // bConfigurationValue
        out.push(1); // bNumConfigurations
        out.push(4); // bNumInterfaces (MI_00..MI_02 UAC 1.0 Audio + MI_03 HID)
    }

    fn handle_output_report_payload(&self, report_id_hint: u8, payload: &[u8]) {
        if payload.is_empty() {
            return;
        }
        let parsed = if payload[0] == DS_OUTPUT_REPORT_USB {
            parse_usb_output_report(payload)
        } else if report_id_hint == DS_OUTPUT_REPORT_USB
            && payload.len() >= DS_OUTPUT_REPORT_USB_MIN_SIZE - 1
        {
            let mut prefixed = Vec::with_capacity(payload.len() + 1);
            prefixed.push(DS_OUTPUT_REPORT_USB);
            prefixed.extend_from_slice(payload);
            parse_usb_output_report(&prefixed)
        } else {
            return;
        };

        match parsed {
            Ok(fb) => merge_parsed_output(&mut self.feedback.lock(), fb),
            Err(e) => {
                trace!(bus_id = %self.bus_id, err = %e, "ignored malformed output report 0x02")
            }
        }
    }

    fn handle_control_transfer(
        &self,
        setup: [u8; 8],
        transfer_buffer_length: u32,
        out_data: &[u8],
    ) -> (i32, u32, Vec<u8>) {
        let bm_request_type = setup[0];
        let b_request = setup[1];
        let w_value = u16::from_le_bytes([setup[2], setup[3]]);
        let w_index = u16::from_le_bytes([setup[4], setup[5]]);
        let w_length = u16::from_le_bytes([setup[6], setup[7]]);

        let req_type = (bm_request_type >> 5) & 0x03;
        let max_len = (w_length as usize).min(transfer_buffer_length as usize);

        match req_type {
            // Standard USB 2.0 requests (Device / Interface / Endpoint)
            0x00 => match b_request {
                // GET_STATUS
                0x00 => {
                    let data = [0x00u8, 0x00u8];
                    let n = data.len().min(max_len);
                    (0, n as u32, data[..n].to_vec())
                }
                // CLEAR_FEATURE / SET_FEATURE
                0x01 | 0x03 => (0, 0, Vec::new()),
                // GET_DESCRIPTOR (includes HID 0x21 and HID Report 0x22 per HID 1.11)
                0x06 => {
                    let desc_type = (w_value >> 8) as u8;
                    let desc_index = (w_value & 0xFF) as u8;
                    let maybe_bytes: Option<Vec<u8>> = match desc_type {
                        0x01 => Some(DEVICE_DESCRIPTOR.to_vec()),
                        0x02 => Some(CONFIG_DESCRIPTOR.to_vec()),
                        0x03 => build_string_descriptor(desc_index, &self.config.serial_tag),
                        0x21 => Some(HID_DESCRIPTOR.to_vec()),
                        0x22 => Some(HID_REPORT_DESCRIPTOR.to_vec()),
                        _ => None,
                    };
                    match maybe_bytes {
                        Some(mut bytes) => {
                            bytes.truncate(max_len);
                            let len = bytes.len() as u32;
                            (0, len, bytes)
                        }
                        None => (ERR_EPIPE, 0, Vec::new()),
                    }
                }
                // GET_CONFIGURATION
                0x08 => {
                    let cfg = self.control.lock().configuration;
                    let n = 1usize.min(max_len);
                    (0, n as u32, if n == 1 { vec![cfg] } else { Vec::new() })
                }
                // SET_CONFIGURATION
                0x09 => {
                    self.control.lock().configuration = (w_value & 0xFF) as u8;
                    (0, 0, Vec::new())
                }
                // GET_INTERFACE
                0x0A => {
                    let iface = (w_index & 0xFF) as usize;
                    let alt = self
                        .control
                        .lock()
                        .alt_settings
                        .get(iface)
                        .copied()
                        .unwrap_or(0);
                    let n = 1usize.min(max_len);
                    (0, n as u32, if n == 1 { vec![alt] } else { Vec::new() })
                }
                // SET_INTERFACE
                0x0B => {
                    let iface = (w_index & 0xFF) as usize;
                    let alt = (w_value & 0xFF) as u8;
                    {
                        let mut ctl = self.control.lock();
                        if iface < ctl.alt_settings.len() {
                            ctl.alt_settings[iface] = alt;
                        }
                    }
                    if let Some(br) = self.config.audio_bridge.as_ref() {
                        if iface == 1 {
                            br.speaker_endpoint_open.store(alt == 1, Ordering::Release);
                            if alt == 0 {
                                br.clear_speaker();
                            }
                        } else if iface == 2 {
                            br.mic_endpoint_open.store(alt == 1, Ordering::Release);
                        }
                    }
                    (0, 0, Vec::new())
                }
                _ => (ERR_EPIPE, 0, Vec::new()),
            },
            // Class requests: UAC 1.0 (Interfaces 0..2 / Endpoints) & HID 1.11 (Interface 3)
            0x01 => {
                let recipient = bm_request_type & 0x1F;
                let dir_in = (bm_request_type & 0x80) != 0;
                let iface = (w_index & 0xFF) as u8;
                let unit_id = (w_index >> 8) as u8;
                let cs = (w_value >> 8) as u8;

                // UAC 1.0 Endpoint Sampling Frequency Control (recipient == 2 Endpoint, cs == 0x01)
                if recipient == 2 && cs == 0x01 {
                    if dir_in {
                        let rate = self.control.lock().sample_rate;
                        let mut b = vec![
                            (rate & 0xFF) as u8,
                            ((rate >> 8) & 0xFF) as u8,
                            ((rate >> 16) & 0xFF) as u8,
                        ];
                        b.truncate(max_len);
                        let len = b.len() as u32;
                        return (0, len, b);
                    } else {
                        if out_data.len() >= 3 {
                            let rate = (out_data[0] as u32)
                                | ((out_data[1] as u32) << 8)
                                | ((out_data[2] as u32) << 16);
                            if rate > 0 {
                                self.control.lock().sample_rate = rate;
                            }
                        }
                        return (0, transfer_buffer_length, Vec::new());
                    }
                }

                // UAC 1.0 Feature Unit 2 (4ch Speaker/Haptics) & Feature Unit 5 (2ch Mic) on Interface 0
                if recipient == 1 && iface == 0 && (unit_id == 2 || unit_id == 5) {
                    let is_spk = unit_id == 2;
                    let cn = (w_value & 0xFF) as u8;
                    let max_ch: u8 = if is_spk { 4 } else { 2 };
                    let valid_vol_cn = cn == 0 || cn == 0xFF || (1..=max_ch).contains(&cn);
                    return match (b_request, cs) {
                        // SET_CUR Mute (0x01)
                        (0x01, 0x01) if !dir_in => {
                            if let Some(&m) = out_data.first() {
                                let mut ctl = self.control.lock();
                                if is_spk {
                                    ctl.spk_mute = m != 0;
                                } else {
                                    ctl.mic_mute = m != 0;
                                }
                            }
                            (0, transfer_buffer_length, Vec::new())
                        }
                        // GET_CUR Mute
                        (0x81, 0x01) if dir_in => {
                            let ctl = self.control.lock();
                            let m = if is_spk { ctl.spk_mute } else { ctl.mic_mute };
                            let n = 1usize.min(max_len);
                            (0, n as u32, vec![u8::from(m); n])
                        }
                        // SET_CUR Volume (0x02)
                        (0x01, 0x02) if !dir_in => {
                            if !valid_vol_cn {
                                return (ERR_EPIPE, 0, Vec::new());
                            }
                            if out_data.len() >= 2 {
                                let v = i16::from_le_bytes([out_data[0], out_data[1]]);
                                let mut ctl = self.control.lock();
                                let vols: &mut [i16] = if is_spk {
                                    &mut ctl.spk_vol_q8
                                } else {
                                    &mut ctl.mic_vol_q8
                                };
                                if cn == 0 || cn == 0xFF {
                                    vols.fill(v);
                                } else {
                                    vols[(cn - 1) as usize] = v;
                                }
                            }
                            (0, transfer_buffer_length, Vec::new())
                        }
                        // GET_CUR Volume
                        (0x81, 0x02) if dir_in => {
                            let ctl = self.control.lock();
                            let vols: &[i16] = if is_spk {
                                &ctl.spk_vol_q8
                            } else {
                                &ctl.mic_vol_q8
                            };
                            let mut b = if cn == 0xFF {
                                let mut all = Vec::with_capacity(vols.len() * 2);
                                for &v in vols {
                                    all.extend_from_slice(&v.to_le_bytes());
                                }
                                all
                            } else if cn == 0 {
                                vols[0].to_le_bytes().to_vec()
                            } else if (1..=max_ch).contains(&cn) {
                                vols[(cn - 1) as usize].to_le_bytes().to_vec()
                            } else {
                                return (ERR_EPIPE, 0, Vec::new());
                            };
                            b.truncate(max_len);
                            let len = b.len() as u32;
                            (0, len, b)
                        }
                        // GET_MIN Volume (-64 dB = -0x4000)
                        (0x82, 0x02) if dir_in => {
                            if !valid_vol_cn {
                                return (ERR_EPIPE, 0, Vec::new());
                            }
                            let mut b = (-0x4000_i16).to_le_bytes().to_vec();
                            b.truncate(max_len);
                            let len = b.len() as u32;
                            (0, len, b)
                        }
                        // GET_MAX Volume (0 dB = 0x0000)
                        (0x83, 0x02) if dir_in => {
                            if !valid_vol_cn {
                                return (ERR_EPIPE, 0, Vec::new());
                            }
                            let mut b = 0_i16.to_le_bytes().to_vec();
                            b.truncate(max_len);
                            let len = b.len() as u32;
                            (0, len, b)
                        }
                        // GET_RES Volume (1 dB = 0x0100)
                        (0x84, 0x02) if dir_in => {
                            if !valid_vol_cn {
                                return (ERR_EPIPE, 0, Vec::new());
                            }
                            let mut b = 0x0100_i16.to_le_bytes().to_vec();
                            b.truncate(max_len);
                            let len = b.len() as u32;
                            (0, len, b)
                        }
                        _ => (ERR_EPIPE, 0, Vec::new()),
                    };
                }

                // HID 1.11 Class requests (Interface 3 / MI_03)
                match b_request {
                    // GET_REPORT
                    0x01 => {
                        let report_type = (w_value >> 8) as u8;
                        let report_id = (w_value & 0xFF) as u8;
                        let mut bytes = match report_type {
                            // Input report
                            1 => self.in_pipe.lock().report.to_vec(),
                            // Feature report
                            3 => match report_id {
                                DS_FEATURE_REPORT_CALIBRATION => build_calibration_feature_05(
                                    self.config.raw_calibration_05.as_ref(),
                                )
                                .to_vec(),
                                FEATURE_REPORT_PAIRING_ID => {
                                    build_pairing_feature_09(self.config.virtual_mac).to_vec()
                                }
                                FEATURE_REPORT_FIRMWARE_ID => build_firmware_feature_20().to_vec(),
                                0x08 => {
                                    let mut stub = vec![0u8; 48];
                                    stub[0] = 0x08;
                                    stub
                                }
                                0x22 => {
                                    let mut stub = vec![0u8; 64];
                                    stub[0] = 0x22;
                                    stub
                                }
                                other => {
                                    let mut stub = vec![0u8; max_len];
                                    if !stub.is_empty() {
                                        stub[0] = other;
                                    }
                                    stub
                                }
                            },
                            _ => return (ERR_EPIPE, 0, Vec::new()),
                        };
                        // Clamp cleanly to `wLength.min(transfer_buffer_length)` with `status = 0`
                        // so `usbip-win2` never triggers a short-transfer error on `HidD_GetFeature`.
                        bytes.truncate(max_len);
                        let len = bytes.len() as u32;
                        (0, len, bytes)
                    }
                    // GET_IDLE
                    0x02 => {
                        let idle = self.control.lock().idle_rate;
                        let n = 1usize.min(max_len);
                        (0, n as u32, if n == 1 { vec![idle] } else { Vec::new() })
                    }
                    // GET_PROTOCOL
                    0x03 => {
                        let proto = self.control.lock().protocol;
                        let n = 1usize.min(max_len);
                        (0, n as u32, if n == 1 { vec![proto] } else { Vec::new() })
                    }
                    // SET_REPORT
                    0x09 => {
                        let report_type = (w_value >> 8) as u8;
                        let report_id = (w_value & 0xFF) as u8;
                        if report_type == 2 || out_data.first() == Some(&DS_OUTPUT_REPORT_USB) {
                            self.handle_output_report_payload(report_id, out_data);
                        }
                        (0, transfer_buffer_length, Vec::new())
                    }
                    // SET_IDLE
                    0x0A => {
                        self.control.lock().idle_rate = (w_value >> 8) as u8;
                        (0, 0, Vec::new())
                    }
                    // SET_PROTOCOL
                    0x0B => {
                        self.control.lock().protocol = (w_value & 0xFF) as u8;
                        (0, 0, Vec::new())
                    }
                    _ => (ERR_EPIPE, 0, Vec::new()),
                }
            }
            _ => (ERR_EPIPE, 0, Vec::new()),
        }
    }
}

struct ServerShared {
    slots: Mutex<HashMap<String, Arc<VirtualDualSenseSlot>>>,
    next_slot_index: AtomicU32,
    shutdown: AtomicBool,
}

/// Pure-Rust loopback USB/IP v1.1.1 server capable of hosting one or more virtual DualSense slots.
pub struct UsbipServer {
    port: u16,
    shared: Arc<ServerShared>,
    listener_thread: Mutex<Option<JoinHandle<()>>>,
}

impl UsbipServer {
    /// Binds a USB/IP v1.1.1 TCP server on `127.0.0.1:<port>` (`0` selects an ephemeral port).
    pub fn bind(port: u16) -> io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", port))?;
        let actual_port = listener.local_addr()?.port();

        let shared = Arc::new(ServerShared {
            slots: Mutex::new(HashMap::new()),
            next_slot_index: AtomicU32::new(0),
            shutdown: AtomicBool::new(false),
        });

        let thread_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name(format!("usbip-srv-{actual_port}"))
            .spawn(move || accept_loop(listener, thread_shared))?;

        debug!(
            port = actual_port,
            "started clean-room USB/IP v1.1.1 loopback server"
        );

        Ok(Self {
            port: actual_port,
            shared,
            listener_thread: Mutex::new(Some(handle)),
        })
    }

    /// Binds the standard USB/IP port `3240`, falling back to an ephemeral port if `3240` is in use.
    pub fn bind_default_or_ephemeral() -> io::Result<Self> {
        match Self::bind(DEFAULT_USBIP_PORT) {
            Ok(srv) => Ok(srv),
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                warn!(
                    port = DEFAULT_USBIP_PORT,
                    "USB/IP default port already in use; binding ephemeral loopback port"
                );
                Self::bind(0)
            }
            Err(e) => Err(e),
        }
    }

    /// Returns the local TCP port this USB/IP server is listening on.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Exports a new virtual DualSense slot (`busid = "1-1"`, `"1-2"`, ...).
    pub fn add_slot(&self, config: VirtualDualSenseConfig) -> Arc<VirtualDualSenseSlot> {
        let idx = self.shared.next_slot_index.fetch_add(1, Ordering::Relaxed);
        let slot = Arc::new(VirtualDualSenseSlot::new(idx, config));
        self.shared
            .slots
            .lock()
            .insert(slot.bus_id.clone(), Arc::clone(&slot));
        debug!(bus_id = %slot.bus_id, serial = %slot.config.serial_tag, "exported virtual DualSense slot");
        slot
    }

    /// Removes an exported virtual DualSense slot and drops any active USB/IP connection to it.
    pub fn remove_slot(&self, bus_id: &str) {
        if let Some(slot) = self.shared.slots.lock().remove(bus_id) {
            slot.disconnect_client();
            debug!(bus_id, "removed virtual DualSense slot");
        }
    }

    /// Gracefully stops the listener and all active client worker threads. Idempotent.
    pub fn shutdown(&self) {
        self.shared.shutdown.store(true, Ordering::Release);

        // Close all active client sockets so client worker threads wake from blocking reads.
        let slots: Vec<Arc<VirtualDualSenseSlot>> = {
            let guard = self.shared.slots.lock();
            guard.values().cloned().collect()
        };
        for slot in slots {
            slot.disconnect_client();
        }

        // Wake the blocking `TcpListener::accept()` loop immediately.
        let _ = TcpStream::connect_timeout(
            &([127, 0, 0, 1], self.port).into(),
            Duration::from_millis(200),
        );

        if let Some(handle) = self.listener_thread.lock().take() {
            let _ = handle.join();
        }
    }
}

impl Drop for UsbipServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn accept_loop(listener: TcpListener, shared: Arc<ServerShared>) {
    let mut workers: Vec<JoinHandle<()>> = Vec::new();

    for incoming in listener.incoming() {
        if shared.shutdown.load(Ordering::Acquire) {
            break;
        }
        match incoming {
            Ok(stream) => {
                if shared.shutdown.load(Ordering::Acquire) {
                    let _ = stream.shutdown(Shutdown::Both);
                    break;
                }
                let _ = stream.set_nodelay(true);
                let worker_shared = Arc::clone(&shared);
                if let Ok(handle) = thread::Builder::new()
                    .name("usbip-client".to_string())
                    .spawn(move || handle_client(stream, worker_shared))
                {
                    workers.push(handle);
                }
                workers.retain(|h| !h.is_finished());
            }
            Err(e) => {
                if shared.shutdown.load(Ordering::Acquire) {
                    break;
                }
                warn!(err = %e, "USB/IP accept error");
            }
        }
    }

    for worker in workers {
        let _ = worker.join();
    }
}

fn handle_client(mut stream: TcpStream, shared: Arc<ServerShared>) {
    let mut op_hdr = [0u8; 8];
    if stream.read_exact(&mut op_hdr).is_err() {
        return;
    }

    let version = u16::from_be_bytes([op_hdr[0], op_hdr[1]]);
    let command = u16::from_be_bytes([op_hdr[2], op_hdr[3]]);
    if version != USBIP_VERSION {
        trace!(version, "rejecting unsupported USB/IP protocol version");
        return;
    }

    match command {
        OP_REQ_DEVLIST => {
            let slots: Vec<Arc<VirtualDualSenseSlot>> = {
                let guard = shared.slots.lock();
                let mut list: Vec<_> = guard.values().cloned().collect();
                list.sort_by_key(|s| s.devnum);
                list
            };

            let mut resp = Vec::with_capacity(12 + slots.len() * (312 + 16));
            resp.extend_from_slice(&USBIP_VERSION.to_be_bytes());
            resp.extend_from_slice(&OP_REP_DEVLIST.to_be_bytes());
            resp.extend_from_slice(&0u32.to_be_bytes()); // status = OK
            resp.extend_from_slice(&(slots.len() as u32).to_be_bytes());

            for slot in &slots {
                slot.encode_usbip_device_record(&mut resp);
                // 4 × usbip_usb_interface (4 bytes each):
                // MI_00: AudioControl (0x01, 0x01, 0x00, 0x00)
                // MI_01: AudioStreaming OUT (0x01, 0x02, 0x00, 0x00)
                // MI_02: AudioStreaming IN (0x01, 0x02, 0x00, 0x00)
                // MI_03: HID (0x03, 0x00, 0x00, 0x00)
                resp.extend_from_slice(&[0x01, 0x01, 0x00, 0x00]);
                resp.extend_from_slice(&[0x01, 0x02, 0x00, 0x00]);
                resp.extend_from_slice(&[0x01, 0x02, 0x00, 0x00]);
                resp.extend_from_slice(&[0x03, 0x00, 0x00, 0x00]);
            }

            let _ = stream.write_all(&resp);
            let _ = stream.flush();
        }
        OP_REQ_IMPORT => {
            let mut busid_buf = [0u8; 32];
            if stream.read_exact(&mut busid_buf).is_err() {
                return;
            }
            let nul_pos = busid_buf
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(busid_buf.len());
            let bus_id = String::from_utf8_lossy(&busid_buf[..nul_pos]).into_owned();

            let slot = shared.slots.lock().get(&bus_id).cloned();
            let Some(slot) = slot else {
                let mut err_resp = [0u8; 8];
                err_resp[0..2].copy_from_slice(&USBIP_VERSION.to_be_bytes());
                err_resp[2..4].copy_from_slice(&OP_REP_IMPORT.to_be_bytes());
                err_resp[4..8].copy_from_slice(&1u32.to_be_bytes()); // status = error
                let _ = stream.write_all(&err_resp);
                return;
            };

            // Replace any stale writer for this slot before installing the new session.
            slot.disconnect_client();

            let Ok(writer_clone) = stream.try_clone() else {
                return;
            };
            let Ok(shutdown_clone) = stream.try_clone() else {
                return;
            };
            let _ = writer_clone.set_nodelay(true);

            let mut resp = Vec::with_capacity(8 + 312);
            resp.extend_from_slice(&USBIP_VERSION.to_be_bytes());
            resp.extend_from_slice(&OP_REP_IMPORT.to_be_bytes());
            resp.extend_from_slice(&0u32.to_be_bytes()); // status = OK
            slot.encode_usbip_device_record(&mut resp);

            if stream.write_all(&resp).is_err() || stream.flush().is_err() {
                return;
            }

            let (iso_tx, iso_rx) = unbounded::<TxFrame>();
            let (other_tx, other_rx) = unbounded::<TxFrame>();
            *slot.tx.lock() = Some(SlotTx {
                other: other_tx.clone(),
            });
            *slot.shutdown_stream.lock() = Some(shutdown_clone);
            slot.imported.store(true, Ordering::Release);
            debug!(bus_id = %slot.bus_id, "USB/IP client imported virtual DualSense");

            let tx_worker = thread::Builder::new()
                .name("usbip-ds-tx".to_string())
                .spawn(move || tx_writer_loop(writer_clone, iso_rx, other_rx))
                .ok();

            let pacer_stop = Arc::new(AtomicBool::new(false));
            let pacer_stop_c = Arc::clone(&pacer_stop);
            let iso_wake = WakeEvent::new().map(Arc::new);
            let iso_wake_c = iso_wake.clone();
            let slot_c = Arc::clone(&slot);
            let shared_c = Arc::clone(&shared);
            let iso_tx_pacer = iso_tx.clone();
            let pacer = thread::Builder::new()
                .name("usbip-ds-iso".to_string())
                .spawn(move || {
                    iso_pacer_loop(slot_c, shared_c, pacer_stop_c, iso_wake_c, iso_tx_pacer)
                })
                .ok();

            run_urb_loop(&mut stream, &slot, &shared, iso_wake.as_deref());

            pacer_stop.store(true, Ordering::Release);
            if let Some(ev) = iso_wake.as_ref() {
                ev.signal();
            }
            if let Some(h) = pacer {
                let _ = h.join();
            }
            slot.disconnect_client();
            drop(iso_tx);
            drop(other_tx);
            if let Some(h) = tx_worker {
                let _ = h.join();
            }
            debug!(bus_id = %slot.bus_id, "USB/IP client disconnected");
        }
        other => {
            trace!(
                command = format_args!("0x{other:04X}"),
                "unknown USB/IP op command"
            );
        }
    }
}

fn run_urb_loop(
    stream: &mut TcpStream,
    slot: &VirtualDualSenseSlot,
    shared: &ServerShared,
    iso_wake: Option<&WakeEvent>,
) {
    boost_thread_priority();
    let mut reader = BufReader::with_capacity(16_384, stream);
    let mut hdr = [0u8; USBIP_HEADER_SIZE];
    let mut out_buf: Vec<u8> = Vec::with_capacity(4096);
    let mut iso_buf: Vec<u8> = Vec::with_capacity(1024);
    let mut pkt_ranges: Vec<(usize, usize)> = Vec::with_capacity(32);
    let mut out_clock = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(Instant::now);
    let mut in_clock = out_clock;
    let mut out_frame: Option<u32> = None;
    let mut in_frame: Option<u32> = None;

    while !shared.shutdown.load(Ordering::Acquire) {
        if reader.read_exact(&mut hdr).is_err() {
            break;
        }

        let command = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let seqnum = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        let _devid = u32::from_be_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
        let direction = u32::from_be_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]);
        let ep = u32::from_be_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]);

        match command {
            USBIP_CMD_SUBMIT => {
                let _transfer_flags = u32::from_be_bytes([hdr[20], hdr[21], hdr[22], hdr[23]]);
                let transfer_len = u32::from_be_bytes([hdr[24], hdr[25], hdr[26], hdr[27]]);
                let start_frame = u32::from_be_bytes([hdr[28], hdr[29], hdr[30], hdr[31]]);
                let num_packets_raw = i32::from_be_bytes([hdr[32], hdr[33], hdr[34], hdr[35]]);
                let num_packets = if num_packets_raw > 0 {
                    num_packets_raw as usize
                } else {
                    0
                };
                let mut setup = [0u8; 8];
                setup.copy_from_slice(&hdr[40..48]);

                out_buf.clear();
                if direction == USBIP_DIR_OUT && transfer_len > 0 {
                    let len = transfer_len as usize;
                    if len > MAX_OUT_TRANSFER_BYTES {
                        warn!(len, "rejecting oversized USB/IP OUT transfer");
                        break;
                    }
                    out_buf.resize(len, 0);
                    if reader.read_exact(&mut out_buf).is_err() {
                        break;
                    }
                }

                let mut packets = Vec::new();
                if num_packets > 0 {
                    if num_packets > MAX_ISO_PACKETS {
                        warn!(num_packets, "rejecting oversized USB/IP ISO packet count");
                        break;
                    }
                    iso_buf.resize(num_packets * 16, 0);
                    if reader.read_exact(&mut iso_buf).is_err() {
                        break;
                    }
                    packets.reserve(num_packets);
                    for chunk in iso_buf.chunks_exact(16) {
                        packets.push(IsoPacketDesc::from_be_bytes(chunk));
                    }
                }

                match (ep, direction) {
                    // EP0 Control IN or OUT
                    (0, _) => {
                        let (status, actual_len, payload) =
                            slot.handle_control_transfer(setup, transfer_len, &out_buf);
                        let resp_payload = if direction == USBIP_DIR_IN {
                            payload.as_slice()
                        } else {
                            &[]
                        };
                        if send_ret_submit_locked(slot, seqnum, status, actual_len, resp_payload)
                            .is_err()
                        {
                            break;
                        }
                    }
                    // Isochronous OUT EP 0x01 (4ch 48kHz Speaker/Haptics)
                    (EP_ISO_OUT, USBIP_DIR_OUT) if !packets.is_empty() => {
                        if let Some(br) = slot.config.audio_bridge.as_ref() {
                            br.speaker_endpoint_open.store(true, Ordering::Release);
                            let (gains, muted) = {
                                let ctl = slot.control.lock();
                                (ctl.spk_vol_q8.map(db_q8_to_linear), ctl.spk_mute)
                            };
                            pkt_ranges.clear();
                            for pkt in &mut packets {
                                let start = pkt.offset as usize;
                                let end = start.saturating_add(pkt.length as usize);
                                if end <= out_buf.len() {
                                    pkt_ranges.push((start, end));
                                }
                                pkt.actual_length = pkt.length;
                                pkt.status = 0;
                            }
                            br.push_speaker_i16_quad_urb(&out_buf, &pkt_ranges, gains, muted);
                        } else {
                            for pkt in &mut packets {
                                pkt.actual_length = pkt.length;
                                pkt.status = 0;
                            }
                        }
                        let (due, assigned_start_frame) = schedule_iso_urb(
                            &mut out_clock,
                            &mut out_frame,
                            Instant::now(),
                            current_usb_frame_ms(),
                            start_frame,
                            packets.len(),
                        );
                        let was_empty = {
                            let mut q = slot.iso_out_pending.lock();
                            let empty = q.is_empty();
                            q.push_back(PendingIsoUrb {
                                seqnum,
                                start_frame: assigned_start_frame,
                                due,
                                packets,
                            });
                            empty
                        };
                        if was_empty {
                            if let Some(ev) = iso_wake {
                                ev.signal();
                            }
                        }
                    }
                    // Isochronous IN EP 0x82 (2ch 48kHz Mic)
                    (EP_ISO_IN, USBIP_DIR_IN) if !packets.is_empty() => {
                        let (due, assigned_start_frame) = schedule_iso_urb(
                            &mut in_clock,
                            &mut in_frame,
                            Instant::now(),
                            current_usb_frame_ms(),
                            start_frame,
                            packets.len(),
                        );
                        let was_empty = {
                            let mut q = slot.iso_in_pending.lock();
                            let empty = q.is_empty();
                            q.push_back(PendingIsoUrb {
                                seqnum,
                                start_frame: assigned_start_frame,
                                due,
                                packets,
                            });
                            empty
                        };
                        if was_empty {
                            if let Some(ev) = iso_wake {
                                ev.signal();
                            }
                        }
                    }
                    // Interrupt IN EP 0x84 (ep == 4, direction == IN)
                    (EP_INTERRUPT_IN, USBIP_DIR_IN) => {
                        let max_len = (transfer_len as usize).min(DS_INPUT_REPORT_USB_SIZE);
                        let immediate_report = {
                            let mut pipe = slot.in_pipe.lock();
                            if pipe.generation > pipe.last_sent_gen && pipe.pending.is_empty() {
                                pipe.last_sent_gen = pipe.generation;
                                Some(pipe.report)
                            } else {
                                pipe.pending.push_back(PendingInUrb { seqnum, max_len });
                                None
                            }
                        };

                        if let Some(report) = immediate_report {
                            if send_ret_submit_locked(
                                slot,
                                seqnum,
                                0,
                                max_len as u32,
                                &report[..max_len],
                            )
                            .is_err()
                            {
                                break;
                            }
                        }
                    }
                    // Interrupt OUT EP 0x03 (ep == 3, direction == OUT)
                    (EP_INTERRUPT_OUT, USBIP_DIR_OUT) => {
                        slot.handle_output_report_payload(DS_OUTPUT_REPORT_USB, &out_buf);
                        if send_ret_submit_locked(slot, seqnum, 0, transfer_len, &[]).is_err() {
                            break;
                        }
                    }
                    _ => {
                        if send_ret_submit_locked(slot, seqnum, ERR_EPIPE, 0, &[]).is_err() {
                            break;
                        }
                    }
                }
            }
            USBIP_CMD_UNLINK => {
                let unlink_seqnum = u32::from_be_bytes([hdr[20], hdr[21], hdr[22], hdr[23]]);
                let mut removed = {
                    let mut pipe = slot.in_pipe.lock();
                    if let Some(pos) = pipe.pending.iter().position(|u| u.seqnum == unlink_seqnum) {
                        pipe.pending.remove(pos);
                        true
                    } else {
                        false
                    }
                };
                if !removed {
                    let mut q = slot.iso_out_pending.lock();
                    if let Some(pos) = q.iter().position(|u| u.seqnum == unlink_seqnum) {
                        q.remove(pos);
                        if q.is_empty() {
                            out_clock = Instant::now()
                                .checked_sub(Duration::from_secs(1))
                                .unwrap_or_else(Instant::now);
                            out_frame = None;
                        }
                        removed = true;
                    }
                }
                if !removed {
                    let mut q = slot.iso_in_pending.lock();
                    if let Some(pos) = q.iter().position(|u| u.seqnum == unlink_seqnum) {
                        q.remove(pos);
                        if q.is_empty() {
                            in_clock = Instant::now()
                                .checked_sub(Duration::from_secs(1))
                                .unwrap_or_else(Instant::now);
                            in_frame = None;
                        }
                        removed = true;
                    }
                }
                let status = if removed { ERR_ECONNRESET } else { 0 };
                if send_ret_unlink_locked(slot, seqnum, status).is_err() {
                    break;
                }
            }
            other => {
                warn!(
                    command = format_args!("0x{other:08X}"),
                    "unexpected USB/IP URB command"
                );
                break;
            }
        }
    }
}

struct WakeEvent(HANDLE);

unsafe impl Send for WakeEvent {}
unsafe impl Sync for WakeEvent {}

impl WakeEvent {
    fn new() -> Option<Self> {
        unsafe { CreateEventW(None, false, false, None) }.ok().map(Self)
    }

    fn signal(&self) {
        unsafe {
            let _ = SetEvent(self.0);
        }
    }

    fn wait_ms(&self, ms: u32) {
        unsafe {
            let _ = WaitForSingleObject(self.0, ms);
        }
    }
}

impl Drop for WakeEvent {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct HighResTimer(HANDLE);

impl HighResTimer {
    fn new() -> Option<Self> {
        let h = unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        }
        .ok()?;
        Some(Self(h))
    }

    fn wait_us_or_event(&self, us: u64, wake: Option<&WakeEvent>) {
        let due_100ns = -((us.max(1) as i64) * 10);
        unsafe {
            if SetWaitableTimerEx(self.0, &due_100ns, 0, None, None, None, 0).is_ok() {
                if let Some(ev) = wake {
                    let handles = [self.0, ev.0];
                    let _ = WaitForMultipleObjects(&handles, false, 100);
                } else {
                    let _ = WaitForSingleObject(self.0, 100);
                }
            } else {
                thread::sleep(Duration::from_micros(us));
            }
        }
    }
}

impl Drop for HighResTimer {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

#[inline]
fn boost_thread_priority() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
}

fn iso_pacer_loop(
    slot: Arc<VirtualDualSenseSlot>,
    shared: Arc<ServerShared>,
    stop: Arc<AtomicBool>,
    iso_wake: Option<Arc<WakeEvent>>,
    iso_tx: Sender<TxFrame>,
) {
    boost_thread_priority();
    let timer = HighResTimer::new();
    while !stop.load(Ordering::Acquire) && !shared.shutdown.load(Ordering::Acquire) {
        let now = Instant::now();

        loop {
            let due_out = {
                let mut q = slot.iso_out_pending.lock();
                if q.front().is_some_and(|u| u.due <= now) {
                    q.pop_front()
                } else {
                    None
                }
            };
            let Some(urb) = due_out else {
                break;
            };
            let total_len: u32 = urb.packets.iter().map(|p| p.actual_length).sum();
            if iso_tx
                .send(TxFrame::IsoSubmit {
                    seqnum: urb.seqnum,
                    status: 0,
                    actual_length: total_len,
                    start_frame: urb.start_frame,
                    payload: Vec::new(),
                    packets: urb.packets,
                })
                .is_err()
            {
                return;
            }
        }

        loop {
            let due_in = {
                let mut q = slot.iso_in_pending.lock();
                if q.front().is_some_and(|u| u.due <= now) {
                    q.pop_front()
                } else {
                    None
                }
            };
            let Some(mut urb) = due_in else {
                break;
            };
            let mut total_bytes = 0usize;
            for pkt in &mut urb.packets {
                // 2ch 48kHz 16-bit PCM = 192 bytes/ms, 4-byte aligned per stereo frame.
                let pkt_bytes = pkt.length.min(192);
                let aligned = (pkt_bytes / 4) * 4;
                pkt.actual_length = aligned;
                pkt.status = 0;
                total_bytes += aligned as usize;
            }
            let mut payload = Vec::with_capacity(total_bytes);
            if let Some(br) = slot.config.audio_bridge.as_ref() {
                let (gains, muted) = {
                    let ctl = slot.control.lock();
                    (ctl.mic_vol_q8.map(db_q8_to_linear), ctl.mic_mute)
                };
                br.pull_mic_i16_stereo_gains(total_bytes / 4, gains, muted, &mut payload);
            } else {
                payload.resize(total_bytes, 0);
            }
            let actual_length = payload.len() as u32;
            if iso_tx
                .send(TxFrame::IsoSubmit {
                    seqnum: urb.seqnum,
                    status: 0,
                    actual_length,
                    start_frame: urb.start_frame,
                    payload,
                    packets: urb.packets,
                })
                .is_err()
            {
                return;
            }
        }

        let earliest = {
            let out_due = slot.iso_out_pending.lock().front().map(|u| u.due);
            let in_due = slot.iso_in_pending.lock().front().map(|u| u.due);
            match (out_due, in_due) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            }
        };
        let now_after = Instant::now();
        if earliest.is_some_and(|d| d <= now_after) {
            continue;
        }
        match earliest {
            Some(d) => {
                let wait_us = d
                    .saturating_duration_since(now_after)
                    .as_micros()
                    .clamp(50, 10_000) as u64;
                if let Some(t) = timer.as_ref() {
                    t.wait_us_or_event(wait_us, iso_wake.as_deref());
                } else {
                    thread::sleep(Duration::from_micros(wait_us));
                }
            }
            None => {
                if let Some(ev) = iso_wake.as_deref() {
                    ev.wait_ms(50);
                } else {
                    thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }
}

fn tx_writer_loop(
    mut stream: TcpStream,
    iso_rx: Receiver<TxFrame>,
    other_rx: Receiver<TxFrame>,
) {
    boost_thread_priority();
    let mut tx_buf: Vec<u8> = Vec::with_capacity(16_384);
    let mut iso_open = true;
    let mut other_open = true;

    while iso_open || other_open {
        let frame = if iso_open && other_open {
            select_biased! {
                recv(iso_rx) -> msg => match msg {
                    Ok(f) => Some(f),
                    Err(_) => {
                        iso_open = false;
                        None
                    }
                },
                recv(other_rx) -> msg => match msg {
                    Ok(f) => Some(f),
                    Err(_) => {
                        other_open = false;
                        None
                    }
                },
            }
        } else if iso_open {
            match iso_rx.recv() {
                Ok(f) => Some(f),
                Err(_) => {
                    iso_open = false;
                    None
                }
            }
        } else {
            match other_rx.recv() {
                Ok(f) => Some(f),
                Err(_) => {
                    other_open = false;
                    None
                }
            }
        };

        let Some(frame) = frame else {
            continue;
        };

        tx_buf.clear();
        append_tx_frame(frame, &mut tx_buf);

        // Coalesce any additional already-queued frames into one loopback WSASend call
        // (zero wait; ISO completions drained first).
        for _ in 0..15 {
            if tx_buf.len() >= 16_384 {
                break;
            }
            if iso_open {
                match iso_rx.try_recv() {
                    Ok(f) => {
                        append_tx_frame(f, &mut tx_buf);
                        continue;
                    }
                    Err(TryRecvError::Disconnected) => iso_open = false,
                    Err(TryRecvError::Empty) => {}
                }
            }
            if other_open {
                match other_rx.try_recv() {
                    Ok(f) => {
                        append_tx_frame(f, &mut tx_buf);
                        continue;
                    }
                    Err(TryRecvError::Disconnected) => other_open = false,
                    Err(TryRecvError::Empty) => {}
                }
            }
            break;
        }

        if stream.write_all(&tx_buf).is_err() {
            let _ = stream.shutdown(Shutdown::Both);
            break;
        }
    }
}

fn append_tx_frame(frame: TxFrame, tx_buf: &mut Vec<u8>) {
    match frame {
        TxFrame::SmallSubmit {
            seqnum,
            status,
            actual_length,
            payload_len,
            payload,
        } => {
            tx_buf.reserve(USBIP_HEADER_SIZE + payload_len);
            tx_buf.extend_from_slice(&USBIP_RET_SUBMIT.to_be_bytes());
            tx_buf.extend_from_slice(&seqnum.to_be_bytes());
            tx_buf.extend_from_slice(&[0u8; 12]); // devid, direction, ep
            tx_buf.extend_from_slice(&status.to_be_bytes());
            tx_buf.extend_from_slice(&actual_length.to_be_bytes());
            tx_buf.extend_from_slice(&[0u8; 20]); // start_frame, number_of_packets, error_count, padding
            tx_buf.extend_from_slice(&payload[..payload_len]);
        }
        TxFrame::LargeSubmit {
            seqnum,
            status,
            actual_length,
            payload,
        } => {
            tx_buf.reserve(USBIP_HEADER_SIZE + payload.len());
            tx_buf.extend_from_slice(&USBIP_RET_SUBMIT.to_be_bytes());
            tx_buf.extend_from_slice(&seqnum.to_be_bytes());
            tx_buf.extend_from_slice(&[0u8; 12]); // devid, direction, ep
            tx_buf.extend_from_slice(&status.to_be_bytes());
            tx_buf.extend_from_slice(&actual_length.to_be_bytes());
            tx_buf.extend_from_slice(&[0u8; 20]); // start_frame, number_of_packets, error_count, padding
            tx_buf.extend_from_slice(&payload);
        }
        TxFrame::IsoSubmit {
            seqnum,
            status,
            actual_length,
            start_frame,
            payload,
            packets,
        } => {
            tx_buf.reserve(USBIP_HEADER_SIZE + payload.len() + packets.len() * 16);
            tx_buf.extend_from_slice(&USBIP_RET_SUBMIT.to_be_bytes());
            tx_buf.extend_from_slice(&seqnum.to_be_bytes());
            tx_buf.extend_from_slice(&[0u8; 12]); // devid, direction, ep
            tx_buf.extend_from_slice(&status.to_be_bytes());
            tx_buf.extend_from_slice(&actual_length.to_be_bytes());
            tx_buf.extend_from_slice(&start_frame.to_be_bytes());
            tx_buf.extend_from_slice(&(packets.len() as u32).to_be_bytes());
            tx_buf.extend_from_slice(&[0u8; 12]); // error_count, padding
            tx_buf.extend_from_slice(&payload);
            for pkt in &packets {
                pkt.write_be_bytes(tx_buf);
            }
        }
        TxFrame::Unlink { seqnum, status } => {
            tx_buf.reserve(USBIP_HEADER_SIZE);
            tx_buf.extend_from_slice(&USBIP_RET_UNLINK.to_be_bytes());
            tx_buf.extend_from_slice(&seqnum.to_be_bytes());
            tx_buf.extend_from_slice(&[0u8; 12]); // devid, direction, ep
            tx_buf.extend_from_slice(&status.to_be_bytes());
            tx_buf.extend_from_slice(&[0u8; 24]); // padding
        }
    }
}

fn send_ret_submit_locked(
    slot: &VirtualDualSenseSlot,
    seqnum: u32,
    status: i32,
    actual_length: u32,
    payload: &[u8],
) -> io::Result<()> {
    let frame = if payload.len() <= DS_INPUT_REPORT_USB_SIZE {
        let mut buf = [0u8; DS_INPUT_REPORT_USB_SIZE];
        buf[..payload.len()].copy_from_slice(payload);
        TxFrame::SmallSubmit {
            seqnum,
            status,
            actual_length,
            payload_len: payload.len(),
            payload: buf,
        }
    } else {
        TxFrame::LargeSubmit {
            seqnum,
            status,
            actual_length,
            payload: payload.to_vec(),
        }
    };
    slot.send_other(frame)
}

fn send_ret_unlink_locked(slot: &VirtualDualSenseSlot, seqnum: u32, status: i32) -> io::Result<()> {
    slot.send_other(TxFrame::Unlink { seqnum, status })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::constants::Transport;
    use crate::protocol::input::{DualSenseButtons, parse_input_report};
    use crate::protocol::output::{OutputState, encode_output_report};
    use crate::protocol::triggers::AdaptiveTriggerEffect;

    fn connect_client(port: u16) -> TcpStream {
        let stream = TcpStream::connect(("127.0.0.1", port)).expect("connect to usbip server");
        stream.set_nodelay(true).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
    }

    fn import_bus_id(stream: &mut TcpStream, bus_id: &str) -> u32 {
        let mut req = Vec::with_capacity(40);
        req.extend_from_slice(&USBIP_VERSION.to_be_bytes());
        req.extend_from_slice(&OP_REQ_IMPORT.to_be_bytes());
        req.extend_from_slice(&0u32.to_be_bytes());
        let mut bus_bytes = [0u8; 32];
        bus_bytes[..bus_id.len()].copy_from_slice(bus_id.as_bytes());
        req.extend_from_slice(&bus_bytes);
        stream.write_all(&req).unwrap();

        let mut hdr = [0u8; 8];
        stream.read_exact(&mut hdr).unwrap();
        assert_eq!(u16::from_be_bytes([hdr[0], hdr[1]]), USBIP_VERSION);
        assert_eq!(u16::from_be_bytes([hdr[2], hdr[3]]), OP_REP_IMPORT);
        let status = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        if status == 0 {
            let mut dev_rec = [0u8; 312];
            stream.read_exact(&mut dev_rec).unwrap();
            let vid = u16::from_be_bytes([dev_rec[300], dev_rec[301]]);
            let pid = u16::from_be_bytes([dev_rec[302], dev_rec[303]]);
            assert_eq!(vid, SONY_VID);
            assert_eq!(pid, DUALSENSE_PID);
        }
        status
    }

    fn send_cmd_submit(
        stream: &mut TcpStream,
        seqnum: u32,
        devid: u32,
        direction: u32,
        ep: u32,
        transfer_len: u32,
        setup: [u8; 8],
        out_payload: &[u8],
    ) {
        let mut pkt = Vec::with_capacity(USBIP_HEADER_SIZE + out_payload.len());
        pkt.extend_from_slice(&USBIP_CMD_SUBMIT.to_be_bytes());
        pkt.extend_from_slice(&seqnum.to_be_bytes());
        pkt.extend_from_slice(&devid.to_be_bytes());
        pkt.extend_from_slice(&direction.to_be_bytes());
        pkt.extend_from_slice(&ep.to_be_bytes());
        pkt.extend_from_slice(&0u32.to_be_bytes()); // transfer_flags
        pkt.extend_from_slice(&transfer_len.to_be_bytes());
        pkt.extend_from_slice(&0u32.to_be_bytes()); // start_frame
        pkt.extend_from_slice(&0u32.to_be_bytes()); // number_of_packets
        pkt.extend_from_slice(&0u32.to_be_bytes()); // interval
        pkt.extend_from_slice(&setup);
        pkt.extend_from_slice(out_payload);
        stream.write_all(&pkt).unwrap();
    }

    fn read_ret_submit(
        stream: &mut TcpStream,
        expect_in_payload: bool,
    ) -> (u32, i32, u32, Vec<u8>) {
        let mut hdr = [0u8; USBIP_HEADER_SIZE];
        stream.read_exact(&mut hdr).unwrap();
        assert_eq!(
            u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]),
            USBIP_RET_SUBMIT
        );
        let seqnum = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        let status = i32::from_be_bytes([hdr[20], hdr[21], hdr[22], hdr[23]]);
        let actual_len = u32::from_be_bytes([hdr[24], hdr[25], hdr[26], hdr[27]]);
        let mut payload = Vec::new();
        if expect_in_payload && actual_len > 0 {
            payload.resize(actual_len as usize, 0);
            stream.read_exact(&mut payload).unwrap();
        }
        (seqnum, status, actual_len, payload)
    }

    #[test]
    fn usbip_devlist_and_import_handshake() {
        let server = UsbipServer::bind(0).unwrap();
        let slot1 = server.add_slot(VirtualDualSenseConfig::default());
        let slot2 = server.add_slot(VirtualDualSenseConfig {
            serial_tag: format!("{VIRTUAL_SERIAL_PREFIX}-02"),
            ..Default::default()
        });
        assert_eq!(slot1.bus_id(), "1-1");
        assert_eq!(slot1.dev_id(), 0x0001_0001);
        assert_eq!(slot2.bus_id(), "1-2");
        assert_eq!(slot2.dev_id(), 0x0001_0002);

        // OP_REQ_DEVLIST
        let mut client = connect_client(server.port());
        let mut req = [0u8; 8];
        req[0..2].copy_from_slice(&USBIP_VERSION.to_be_bytes());
        req[2..4].copy_from_slice(&OP_REQ_DEVLIST.to_be_bytes());
        client.write_all(&req).unwrap();

        let mut rep_hdr = [0u8; 12];
        client.read_exact(&mut rep_hdr).unwrap();
        assert_eq!(u16::from_be_bytes([rep_hdr[0], rep_hdr[1]]), USBIP_VERSION);
        assert_eq!(u16::from_be_bytes([rep_hdr[2], rep_hdr[3]]), OP_REP_DEVLIST);
        assert_eq!(
            u32::from_be_bytes([rep_hdr[4], rep_hdr[5], rep_hdr[6], rep_hdr[7]]),
            0
        );
        assert_eq!(
            u32::from_be_bytes([rep_hdr[8], rep_hdr[9], rep_hdr[10], rep_hdr[11]]),
            2
        );

        for expected_bus in ["1-1", "1-2"] {
            let mut dev = [0u8; 312];
            client.read_exact(&mut dev).unwrap();
            let bus_nul = dev[256..288].iter().position(|&b| b == 0).unwrap();
            assert_eq!(&dev[256..256 + bus_nul], expected_bus.as_bytes());
            assert_eq!(
                u32::from_be_bytes([dev[296], dev[297], dev[298], dev[299]]),
                USB_SPEED_FULL
            );
            assert_eq!(u16::from_be_bytes([dev[300], dev[301]]), SONY_VID);
            assert_eq!(u16::from_be_bytes([dev[302], dev[303]]), DUALSENSE_PID);
            assert_eq!(dev[311], 4); // bNumInterfaces (MI_00..MI_02 Audio + MI_03 HID)

            let expected_ifaces = [
                [0x01, 0x01, 0x00, 0x00],
                [0x01, 0x02, 0x00, 0x00],
                [0x01, 0x02, 0x00, 0x00],
                [0x03, 0x00, 0x00, 0x00],
            ];
            for expected_iface in expected_ifaces {
                let mut iface = [0u8; 4];
                client.read_exact(&mut iface).unwrap();
                assert_eq!(iface, expected_iface);
            }
        }

        // OP_REQ_IMPORT unknown busid -> error status 1
        let mut bad_client = connect_client(server.port());
        assert_eq!(import_bus_id(&mut bad_client, "9-9"), 1);

        // OP_REQ_IMPORT valid busid -> status 0
        let mut ok_client = connect_client(server.port());
        assert_eq!(import_bus_id(&mut ok_client, "1-1"), 0);
    }

    #[test]
    fn usbip_ep0_descriptors_and_feature_reports() {
        let server = UsbipServer::bind(0).unwrap();
        let cfg = VirtualDualSenseConfig {
            raw_calibration_05: None,
            virtual_mac: [0x02, 0x44, 0x53, 0x4D, 0x00, 0x07],
            serial_tag: format!("{VIRTUAL_SERIAL_PREFIX}-99"),
            audio_bridge: None,
        };
        let slot = server.add_slot(cfg.clone());

        let mut client = connect_client(server.port());
        assert_eq!(import_bus_id(&mut client, slot.bus_id()), 0);

        // 1. GET_DESCRIPTOR Device (0x01)
        send_cmd_submit(
            &mut client,
            1,
            slot.dev_id(),
            USBIP_DIR_IN,
            0,
            18,
            [0x80, 0x06, 0x00, 0x01, 0x00, 0x00, 18, 0],
            &[],
        );
        let (seq, st, len, data) = read_ret_submit(&mut client, true);
        assert_eq!((seq, st, len), (1, 0, 18));
        assert_eq!(data, DEVICE_DESCRIPTOR);

        // 2. GET_DESCRIPTOR Config (0x02)
        send_cmd_submit(
            &mut client,
            2,
            slot.dev_id(),
            USBIP_DIR_IN,
            0,
            255,
            [0x80, 0x06, 0x00, 0x02, 0x00, 0x00, 255, 0],
            &[],
        );
        let (_, st, len, data) = read_ret_submit(&mut client, true);
        assert_eq!((st, len as usize), (0, CONFIG_DESCRIPTOR.len()));
        assert_eq!(data, CONFIG_DESCRIPTOR);

        // 3. GET_DESCRIPTOR HID Report (0x22) on Interface 3 (MI_03)
        let rep_len = HID_REPORT_DESCRIPTOR.len() as u16;
        let [rl_lo, rl_hi] = (rep_len + 64).to_le_bytes();
        send_cmd_submit(
            &mut client,
            3,
            slot.dev_id(),
            USBIP_DIR_IN,
            0,
            (rep_len + 64) as u32,
            [0x81, 0x06, 0x00, 0x22, 0x03, 0x00, rl_lo, rl_hi],
            &[],
        );
        let (_, st, len, data) = read_ret_submit(&mut client, true);
        assert_eq!((st, len as usize), (0, HID_REPORT_DESCRIPTOR.len()));
        assert_eq!(data, HID_REPORT_DESCRIPTOR);

        // 4. GET_DESCRIPTOR String index 3 (Serial) & invalid index 9 (STALL -32)
        send_cmd_submit(
            &mut client,
            4,
            slot.dev_id(),
            USBIP_DIR_IN,
            0,
            255,
            [0x80, 0x06, 0x03, 0x03, 0x09, 0x04, 255, 0],
            &[],
        );
        let (_, st, _, data) = read_ret_submit(&mut client, true);
        assert_eq!(st, 0);
        assert_eq!(data, build_string_descriptor(3, &cfg.serial_tag).unwrap());

        send_cmd_submit(
            &mut client,
            5,
            slot.dev_id(),
            USBIP_DIR_IN,
            0,
            64,
            [0x80, 0x06, 0x09, 0x03, 0x09, 0x04, 64, 0],
            &[],
        );
        let (_, st, len, _) = read_ret_submit(&mut client, true);
        assert_eq!((st, len), (ERR_EPIPE, 0));

        // 5. HID GET_REPORT Feature 0x05 (with oversized transfer_buffer_length=64 -> usbip-win2#203 test!)
        send_cmd_submit(
            &mut client,
            6,
            slot.dev_id(),
            USBIP_DIR_IN,
            0,
            64,
            [0xA1, 0x01, 0x05, 0x03, 0x00, 0x00, 64, 0],
            &[],
        );
        let (_, st, len, data) = read_ret_submit(&mut client, true);
        assert_eq!((st, len), (0, 41));
        assert_eq!(data, build_calibration_feature_05(None));

        // 6. HID GET_REPORT Feature 0x09 (MAC) & clamped short wLength=8
        send_cmd_submit(
            &mut client,
            7,
            slot.dev_id(),
            USBIP_DIR_IN,
            0,
            20,
            [0xA1, 0x01, 0x09, 0x03, 0x00, 0x00, 20, 0],
            &[],
        );
        let (_, st, len, data) = read_ret_submit(&mut client, true);
        assert_eq!((st, len), (0, 20));
        assert_eq!(data, build_pairing_feature_09(cfg.virtual_mac));

        send_cmd_submit(
            &mut client,
            8,
            slot.dev_id(),
            USBIP_DIR_IN,
            0,
            8,
            [0xA1, 0x01, 0x09, 0x03, 0x00, 0x00, 8, 0],
            &[],
        );
        let (_, st, len, data) = read_ret_submit(&mut client, true);
        assert_eq!((st, len), (0, 8));
        assert_eq!(data, &build_pairing_feature_09(cfg.virtual_mac)[..8]);

        // 7. HID GET_REPORT Feature 0x20 (Firmware Info)
        send_cmd_submit(
            &mut client,
            9,
            slot.dev_id(),
            USBIP_DIR_IN,
            0,
            64,
            [0xA1, 0x01, 0x20, 0x03, 0x00, 0x00, 64, 0],
            &[],
        );
        let (_, st, len, data) = read_ret_submit(&mut client, true);
        assert_eq!((st, len), (0, 64));
        assert_eq!(data, build_firmware_feature_20());

        // 8. SET_CONFIGURATION + GET_CONFIGURATION
        send_cmd_submit(
            &mut client,
            10,
            slot.dev_id(),
            USBIP_DIR_OUT,
            0,
            0,
            [0x00, 0x09, 0x01, 0x00, 0x00, 0x00, 0, 0],
            &[],
        );
        let (_, st, len, _) = read_ret_submit(&mut client, false);
        assert_eq!((st, len), (0, 0));

        send_cmd_submit(
            &mut client,
            11,
            slot.dev_id(),
            USBIP_DIR_IN,
            0,
            1,
            [0x80, 0x08, 0x00, 0x00, 0x00, 0x00, 1, 0],
            &[],
        );
        let (_, st, len, data) = read_ret_submit(&mut client, true);
        assert_eq!((st, len, data), (0, 1, vec![1]));

        // 9. UAC 1.0 SET_INTERFACE(1, 1) + GET_CUR Volume on Feature Unit 2 + ISO OUT/IN
        send_cmd_submit(
            &mut client,
            12,
            slot.dev_id(),
            USBIP_DIR_OUT,
            0,
            0,
            [0x01, 0x0B, 0x01, 0x00, 0x01, 0x00, 0, 0],
            &[],
        );
        let (_, st, len, _) = read_ret_submit(&mut client, false);
        assert_eq!((st, len), (0, 0));

        send_cmd_submit(
            &mut client,
            13,
            slot.dev_id(),
            USBIP_DIR_IN,
            0,
            2,
            [0xA1, 0x81, 0x00, 0x02, 0x00, 0x02, 2, 0],
            &[],
        );
        let (_, st, len, data) = read_ret_submit(&mut client, true);
        assert_eq!((st, len, data), (0, 2, vec![0, 0]));

        // ISO OUT: 1 packet of 384 bytes (4ch 48kHz 16-bit PCM)
        let mut iso_out = Vec::with_capacity(USBIP_HEADER_SIZE + 384 + 16);
        let mut hdr = [0u8; USBIP_HEADER_SIZE];
        hdr[0..4].copy_from_slice(&USBIP_CMD_SUBMIT.to_be_bytes());
        hdr[4..8].copy_from_slice(&14u32.to_be_bytes());
        hdr[8..12].copy_from_slice(&slot.dev_id().to_be_bytes());
        hdr[12..16].copy_from_slice(&USBIP_DIR_OUT.to_be_bytes());
        hdr[16..20].copy_from_slice(&EP_ISO_OUT.to_be_bytes());
        hdr[24..28].copy_from_slice(&384u32.to_be_bytes());
        hdr[32..36].copy_from_slice(&1u32.to_be_bytes());
        iso_out.extend_from_slice(&hdr);
        iso_out.extend_from_slice(&[0u8; 384]);
        IsoPacketDesc {
            offset: 0,
            length: 384,
            actual_length: 0,
            status: 0,
        }
        .write_be_bytes(&mut iso_out);
        client.write_all(&iso_out).unwrap();
        let mut ret_out = [0u8; USBIP_HEADER_SIZE + 16];
        client.read_exact(&mut ret_out).unwrap();
        assert_eq!(
            u32::from_be_bytes([ret_out[24], ret_out[25], ret_out[26], ret_out[27]]),
            384
        );

        // ISO IN: 1 packet of 192 bytes (2ch 48kHz 16-bit silence)
        let mut iso_in = Vec::with_capacity(USBIP_HEADER_SIZE + 16);
        let mut in_hdr = [0u8; USBIP_HEADER_SIZE];
        in_hdr[0..4].copy_from_slice(&USBIP_CMD_SUBMIT.to_be_bytes());
        in_hdr[4..8].copy_from_slice(&15u32.to_be_bytes());
        in_hdr[8..12].copy_from_slice(&slot.dev_id().to_be_bytes());
        in_hdr[12..16].copy_from_slice(&USBIP_DIR_IN.to_be_bytes());
        in_hdr[16..20].copy_from_slice(&EP_ISO_IN.to_be_bytes());
        in_hdr[24..28].copy_from_slice(&192u32.to_be_bytes());
        in_hdr[32..36].copy_from_slice(&1u32.to_be_bytes());
        iso_in.extend_from_slice(&in_hdr);
        IsoPacketDesc {
            offset: 0,
            length: 192,
            actual_length: 0,
            status: 0,
        }
        .write_be_bytes(&mut iso_in);
        client.write_all(&iso_in).unwrap();
        let mut ret_in = vec![0u8; USBIP_HEADER_SIZE + 192 + 16];
        client.read_exact(&mut ret_in).unwrap();
        assert_eq!(
            u32::from_be_bytes([ret_in[24], ret_in[25], ret_in[26], ret_in[27]]),
            192
        );
    }

    #[test]
    fn usbip_interrupt_in_out_coalescing_and_unlink() {
        let server = UsbipServer::bind(0).unwrap();
        let slot = server.add_slot(VirtualDualSenseConfig::default());

        let mut client = connect_client(server.port());
        assert_eq!(import_bus_id(&mut client, slot.bus_id()), 0);

        // 1. First Interrupt IN URB completes immediately with the initial centered neutral report.
        send_cmd_submit(
            &mut client,
            100,
            slot.dev_id(),
            USBIP_DIR_IN,
            EP_INTERRUPT_IN,
            64,
            [0; 8],
            &[],
        );
        let (seq, st, len, data) = read_ret_submit(&mut client, true);
        assert_eq!((seq, st, len), (100, 0, 64));
        let parsed0 = parse_input_report(&data, Transport::Usb, false).unwrap();
        assert_eq!(parsed0.left_x, 0x80);
        assert_eq!(parsed0.left_y, 0x80);
        assert_eq!(parsed0.dpad, DPad::Center);

        // 2. Second Interrupt IN URB stays pending until `slot.submit_report` pushes a fresh frame.
        send_cmd_submit(
            &mut client,
            101,
            slot.dev_id(),
            USBIP_DIR_IN,
            EP_INTERRUPT_IN,
            64,
            [0; 8],
            &[],
        );

        let live_state = RawInputState {
            left_x: 0xFF,
            left_y: 0x10,
            right_x: 0x40,
            right_y: 0xC0,
            l2_analog: 180,
            r2_analog: 255,
            seq_number: 7,
            dpad: DPad::NorthEast,
            buttons: DualSenseButtons::CROSS | DualSenseButtons::R1,
            ..Default::default()
        };
        let mut encoded = [0u8; 64];
        encode_usb_input_report(&live_state, &mut encoded);

        let slot_for_push = Arc::clone(&slot);
        let pusher = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            slot_for_push.submit_report(&encoded);
        });

        let (seq, st, len, data) = read_ret_submit(&mut client, true);
        pusher.join().unwrap();
        assert_eq!((seq, st, len), (101, 0, 64));
        let parsed1 = parse_input_report(&data, Transport::Usb, false).unwrap();
        assert_eq!(parsed1.left_x, 0xFF);
        assert_eq!(parsed1.r2_analog, 255);
        assert_eq!(parsed1.dpad, DPad::NorthEast);
        assert_eq!(
            parsed1.buttons,
            DualSenseButtons::CROSS | DualSenseButtons::R1
        );

        // 3. Interrupt OUT EP 0x03: trigger-only followed by rumble-only must coalesce cleanly!
        let trig_effect = AdaptiveTriggerEffect::Weapon {
            start_position: 2,
            end_position: 6,
            strength: 7,
        };
        let mut out_trig = [0u8; 48];
        encode_output_report(
            &OutputState {
                update_right_trigger: true,
                right_trigger: trig_effect,
                ..Default::default()
            },
            Transport::Usb,
            0,
            &mut out_trig,
        )
        .unwrap();
        send_cmd_submit(
            &mut client,
            200,
            slot.dev_id(),
            USBIP_DIR_OUT,
            EP_INTERRUPT_OUT,
            48,
            [0; 8],
            &out_trig,
        );
        let (seq, st, len, _) = read_ret_submit(&mut client, false);
        assert_eq!((seq, st, len), (200, 0, 48));

        let mut out_rumble = [0u8; 48];
        encode_output_report(
            &OutputState {
                update_rumble: true,
                motor_left: 220,
                motor_right: 90,
                ..Default::default()
            },
            Transport::Usb,
            0,
            &mut out_rumble,
        )
        .unwrap();
        send_cmd_submit(
            &mut client,
            201,
            slot.dev_id(),
            USBIP_DIR_OUT,
            EP_INTERRUPT_OUT,
            48,
            [0; 8],
            &out_rumble,
        );
        let (seq, st, len, _) = read_ret_submit(&mut client, false);
        assert_eq!((seq, st, len), (201, 0, 48));

        // 4. EP0 SET_REPORT Output 0x02 lightbar merges into the same coalesced mailbox!
        let mut out_rgb = [0u8; 48];
        encode_output_report(
            &OutputState {
                update_lightbar: true,
                lightbar_rgb: [15, 160, 250],
                ..Default::default()
            },
            Transport::Usb,
            0,
            &mut out_rgb,
        )
        .unwrap();
        send_cmd_submit(
            &mut client,
            202,
            slot.dev_id(),
            USBIP_DIR_OUT,
            0,
            48,
            [0x21, 0x09, 0x02, 0x02, 0x00, 0x00, 48, 0],
            &out_rgb,
        );
        let (seq, st, len, _) = read_ret_submit(&mut client, false);
        assert_eq!((seq, st, len), (202, 0, 48));

        let merged = slot.poll_feedback().expect("coalesced feedback available");
        assert_eq!(merged.right_trigger_raw, Some(trig_effect.encode()));
        assert_eq!(merged.rumble, Some((220, 90)));
        assert_eq!(merged.lightbar_rgb, Some([15, 160, 250]));
        assert_eq!(slot.poll_feedback(), None);

        // 5. USBIP_CMD_UNLINK cancels a pending Interrupt IN URB with -ECONNRESET (-104).
        send_cmd_submit(
            &mut client,
            300,
            slot.dev_id(),
            USBIP_DIR_IN,
            EP_INTERRUPT_IN,
            64,
            [0; 8],
            &[],
        );

        let mut unlink_pkt = [0u8; USBIP_HEADER_SIZE];
        unlink_pkt[0..4].copy_from_slice(&USBIP_CMD_UNLINK.to_be_bytes());
        unlink_pkt[4..8].copy_from_slice(&301u32.to_be_bytes());
        unlink_pkt[8..12].copy_from_slice(&slot.dev_id().to_be_bytes());
        unlink_pkt[20..24].copy_from_slice(&300u32.to_be_bytes()); // unlink_seqnum
        client.write_all(&unlink_pkt).unwrap();

        let mut ret_unlink = [0u8; USBIP_HEADER_SIZE];
        client.read_exact(&mut ret_unlink).unwrap();
        assert_eq!(
            u32::from_be_bytes([ret_unlink[0], ret_unlink[1], ret_unlink[2], ret_unlink[3]]),
            USBIP_RET_UNLINK
        );
        assert_eq!(
            u32::from_be_bytes([ret_unlink[4], ret_unlink[5], ret_unlink[6], ret_unlink[7]]),
            301
        );
        assert_eq!(
            i32::from_be_bytes([
                ret_unlink[20],
                ret_unlink[21],
                ret_unlink[22],
                ret_unlink[23]
            ]),
            ERR_ECONNRESET
        );

        // Unlinking an already-cancelled seqnum returns status 0.
        unlink_pkt[4..8].copy_from_slice(&302u32.to_be_bytes());
        client.write_all(&unlink_pkt).unwrap();
        client.read_exact(&mut ret_unlink).unwrap();
        assert_eq!(
            i32::from_be_bytes([
                ret_unlink[20],
                ret_unlink[21],
                ret_unlink[22],
                ret_unlink[23]
            ]),
            0
        );
    }

    #[test]
    fn usbip_composite_audio_bridges_quad_out_and_stereo_mic_in() {
        let bridge = Arc::new(SharedAudioBridge::new());
        let server = UsbipServer::bind(0).unwrap();
        let slot = server.add_slot(VirtualDualSenseConfig {
            audio_bridge: Some(Arc::clone(&bridge)),
            ..Default::default()
        });

        let mut client = connect_client(server.port());
        assert_eq!(import_bus_id(&mut client, slot.bus_id()), 0);

        // Open Speaker (iface 1) and Mic (iface 2) streaming alt settings.
        for (seq, iface) in [(1u32, 1u8), (2u32, 2u8)] {
            send_cmd_submit(
                &mut client,
                seq,
                slot.dev_id(),
                USBIP_DIR_OUT,
                0,
                0,
                [0x01, 0x0B, 1, 0, iface, 0, 0, 0],
                &[],
            );
            let (_, st, _, _) = read_ret_submit(&mut client, false);
            assert_eq!(st, 0);
        }
        assert!(bridge.speaker_endpoint_open.load(Ordering::Acquire));
        assert!(bridge.mic_endpoint_open.load(Ordering::Acquire));

        // ISO OUT: 48 quad frames (384 bytes): FL=+0.5, FR=-0.5, RL=+0.25, RR=-0.25
        let mut iso_out = Vec::with_capacity(USBIP_HEADER_SIZE + 384 + 16);
        let mut hdr = [0u8; USBIP_HEADER_SIZE];
        hdr[0..4].copy_from_slice(&USBIP_CMD_SUBMIT.to_be_bytes());
        hdr[4..8].copy_from_slice(&10u32.to_be_bytes());
        hdr[8..12].copy_from_slice(&slot.dev_id().to_be_bytes());
        hdr[12..16].copy_from_slice(&USBIP_DIR_OUT.to_be_bytes());
        hdr[16..20].copy_from_slice(&EP_ISO_OUT.to_be_bytes());
        hdr[24..28].copy_from_slice(&384u32.to_be_bytes());
        hdr[32..36].copy_from_slice(&1u32.to_be_bytes());
        iso_out.extend_from_slice(&hdr);
        for _ in 0..48 {
            iso_out.extend_from_slice(&16384_i16.to_le_bytes()); // FL
            iso_out.extend_from_slice(&(-16384_i16).to_le_bytes()); // FR
            iso_out.extend_from_slice(&8192_i16.to_le_bytes()); // RL
            iso_out.extend_from_slice(&(-8192_i16).to_le_bytes()); // RR
        }
        IsoPacketDesc {
            offset: 0,
            length: 384,
            actual_length: 0,
            status: 0,
        }
        .write_be_bytes(&mut iso_out);
        client.write_all(&iso_out).unwrap();
        let mut ret_out = [0u8; USBIP_HEADER_SIZE + 16];
        client.read_exact(&mut ret_out).unwrap();
        assert_eq!(bridge.speaker_ring.lock().len(), 48);
        assert_eq!(bridge.haptics_ring.lock().len(), 48);
        let (fl, fr) = bridge.speaker_ring.lock()[0];
        assert!((fl - 0.5).abs() < 1e-3 && (fr + 0.5).abs() < 1e-3);
        let (rl, rr) = bridge.haptics_ring.lock()[0];
        assert!((rl - 0.25).abs() < 1e-3 && (rr + 0.25).abs() < 1e-3);

        // ISO IN: push 48 mono mic samples -> read 192 bytes (48 duplicated stereo frames)
        bridge.push_mic_mono_f32(&vec![0.5_f32; 48]);
        let mut iso_in = Vec::with_capacity(USBIP_HEADER_SIZE + 16);
        let mut in_hdr = [0u8; USBIP_HEADER_SIZE];
        in_hdr[0..4].copy_from_slice(&USBIP_CMD_SUBMIT.to_be_bytes());
        in_hdr[4..8].copy_from_slice(&11u32.to_be_bytes());
        in_hdr[8..12].copy_from_slice(&slot.dev_id().to_be_bytes());
        in_hdr[12..16].copy_from_slice(&USBIP_DIR_IN.to_be_bytes());
        in_hdr[16..20].copy_from_slice(&EP_ISO_IN.to_be_bytes());
        in_hdr[24..28].copy_from_slice(&192u32.to_be_bytes());
        in_hdr[32..36].copy_from_slice(&1u32.to_be_bytes());
        iso_in.extend_from_slice(&in_hdr);
        IsoPacketDesc {
            offset: 0,
            length: 192,
            actual_length: 0,
            status: 0,
        }
        .write_be_bytes(&mut iso_in);
        client.write_all(&iso_in).unwrap();
        let mut ret_in = vec![0u8; USBIP_HEADER_SIZE + 192 + 16];
        client.read_exact(&mut ret_in).unwrap();
        let l0 = i16::from_le_bytes([ret_in[48], ret_in[49]]);
        let r0 = i16::from_le_bytes([ret_in[50], ret_in[51]]);
        assert!(l0 > 16000 && r0 == l0, "expected duplicated stereo mic samples, got ({l0}, {r0})");

        // Close Speaker (iface 1 alt 0) clears ring and marks endpoint closed.
        send_cmd_submit(
            &mut client,
            12,
            slot.dev_id(),
            USBIP_DIR_OUT,
            0,
            0,
            [0x01, 0x0B, 0, 0, 1, 0, 0, 0],
            &[],
        );
        let (_, st, _, _) = read_ret_submit(&mut client, false);
        assert_eq!(st, 0);
        assert!(!bridge.speaker_endpoint_open.load(Ordering::Acquire));
        assert!(bridge.speaker_ring.lock().is_empty());
        assert!(bridge.haptics_ring.lock().is_empty());
    }

    #[test]
    fn usbip_uac_per_channel_volume_controls_and_quad_scaling() {
        let bridge = Arc::new(SharedAudioBridge::new());
        let server = UsbipServer::bind(0).unwrap();
        let slot = server.add_slot(VirtualDualSenseConfig {
            audio_bridge: Some(Arc::clone(&bridge)),
            ..Default::default()
        });

        let mut client = connect_client(server.port());
        assert_eq!(import_bus_id(&mut client, slot.bus_id()), 0);

        // Set Feature Unit 2 (4ch Speaker/Haptics) volumes independently:
        // ch1 (FL) = -6 dB (-0x0600), ch2 (FR) = -12 dB (-0x0C00), ch3 (RL) = 0 dB, ch4 (RR) = -64 dB (silent)
        let spk_vols: [(u8, i16); 4] = [
            (1, -0x0600),
            (2, -0x0C00),
            (3, 0x0000),
            (4, -0x4000),
        ];
        let mut seq = 1u32;
        for (cn, vol) in spk_vols {
            send_cmd_submit(
                &mut client,
                seq,
                slot.dev_id(),
                USBIP_DIR_OUT,
                0,
                2,
                [0x21, 0x01, cn, 0x02, 0x00, 0x02, 2, 0],
                &vol.to_le_bytes(),
            );
            let (_, st, _, _) = read_ret_submit(&mut client, false);
            assert_eq!(st, 0);
            seq += 1;
        }

        // Verify GET_CUR returns each channel's independent volume.
        for (cn, expected) in spk_vols {
            send_cmd_submit(
                &mut client,
                seq,
                slot.dev_id(),
                USBIP_DIR_IN,
                0,
                2,
                [0xA1, 0x81, cn, 0x02, 0x00, 0x02, 2, 0],
                &[],
            );
            let (_, st, len, data) = read_ret_submit(&mut client, true);
            assert_eq!((st, len), (0, 2));
            assert_eq!(i16::from_le_bytes([data[0], data[1]]), expected);
            seq += 1;
        }

        // Verify out-of-range channel (cn = 5) stalls with ERR_EPIPE on FU 2.
        send_cmd_submit(
            &mut client,
            seq,
            slot.dev_id(),
            USBIP_DIR_IN,
            0,
            2,
            [0xA1, 0x81, 5, 0x02, 0x00, 0x02, 2, 0],
            &[],
        );
        let (_, st, len, _) = read_ret_submit(&mut client, true);
        assert_eq!((st, len), (ERR_EPIPE, 0));
        seq += 1;

        // Verify Feature Unit 5 (2ch Mic) per-channel SET_CUR/GET_CUR and out-of-range cn = 3 stall.
        for (cn, vol) in [(1u8, -0x0300_i16), (2u8, -0x0900_i16)] {
            send_cmd_submit(
                &mut client,
                seq,
                slot.dev_id(),
                USBIP_DIR_OUT,
                0,
                2,
                [0x21, 0x01, cn, 0x02, 0x00, 0x05, 2, 0],
                &vol.to_le_bytes(),
            );
            let (_, st, _, _) = read_ret_submit(&mut client, false);
            assert_eq!(st, 0);
            seq += 1;

            send_cmd_submit(
                &mut client,
                seq,
                slot.dev_id(),
                USBIP_DIR_IN,
                0,
                2,
                [0xA1, 0x81, cn, 0x02, 0x00, 0x05, 2, 0],
                &[],
            );
            let (_, st, len, data) = read_ret_submit(&mut client, true);
            assert_eq!((st, len), (0, 2));
            assert_eq!(i16::from_le_bytes([data[0], data[1]]), vol);
            seq += 1;
        }
        send_cmd_submit(
            &mut client,
            seq,
            slot.dev_id(),
            USBIP_DIR_IN,
            0,
            2,
            [0xA1, 0x81, 3, 0x02, 0x00, 0x05, 2, 0],
            &[],
        );
        let (_, st, len, _) = read_ret_submit(&mut client, true);
        assert_eq!((st, len), (ERR_EPIPE, 0));
        seq += 1;

        // Send a 4-channel quad ISO OUT packet with identical amplitude (+0.5) on all 4 channels
        // and confirm FL/FR (speaker) and RL/RR (haptics) scale independently per channel.
        let mut iso_out = Vec::with_capacity(USBIP_HEADER_SIZE + 384 + 16);
        let mut hdr = [0u8; USBIP_HEADER_SIZE];
        hdr[0..4].copy_from_slice(&USBIP_CMD_SUBMIT.to_be_bytes());
        hdr[4..8].copy_from_slice(&seq.to_be_bytes());
        hdr[8..12].copy_from_slice(&slot.dev_id().to_be_bytes());
        hdr[12..16].copy_from_slice(&USBIP_DIR_OUT.to_be_bytes());
        hdr[16..20].copy_from_slice(&EP_ISO_OUT.to_be_bytes());
        hdr[24..28].copy_from_slice(&384u32.to_be_bytes());
        hdr[32..36].copy_from_slice(&1u32.to_be_bytes());
        iso_out.extend_from_slice(&hdr);
        for _ in 0..48 {
            for _ in 0..4 {
                iso_out.extend_from_slice(&16384_i16.to_le_bytes());
            }
        }
        IsoPacketDesc {
            offset: 0,
            length: 384,
            actual_length: 0,
            status: 0,
        }
        .write_be_bytes(&mut iso_out);
        client.write_all(&iso_out).unwrap();
        let mut ret_out = [0u8; USBIP_HEADER_SIZE + 16];
        client.read_exact(&mut ret_out).unwrap();

        let (fl, fr) = bridge.speaker_ring.lock()[0];
        let (rl, rr) = bridge.haptics_ring.lock()[0];
        let expected_fl = 0.5 * db_q8_to_linear(-0x0600);
        let expected_fr = 0.5 * db_q8_to_linear(-0x0C00);
        assert!((fl - expected_fl).abs() < 1e-3, "FL={fl}, expected={expected_fl}");
        assert!((fr - expected_fr).abs() < 1e-3, "FR={fr}, expected={expected_fr}");
        assert!((rl - 0.5).abs() < 1e-3, "RL={rl}, expected=0.5");
        assert!(rr.abs() < 1e-5, "RR={rr}, expected=0.0");
    }

    #[test]
    fn iso_schedule_prevents_burst_after_stall_and_preserves_phase_lock() {
        let t0 = Instant::now();
        let mut clock = t0.checked_sub(Duration::from_secs(1)).unwrap_or(t0);

        // Pipelined 10 ms URBs stay locked to exact +10 ms intervals with zero drift.
        let due1 = schedule_iso_due(&mut clock, t0, 10);
        let due2 = schedule_iso_due(&mut clock, t0 + Duration::from_micros(100), 10);
        let due3 = schedule_iso_due(&mut clock, t0 + Duration::from_millis(10), 10);
        assert_eq!(due1, t0 + Duration::from_millis(10));
        assert_eq!(due2, t0 + Duration::from_millis(20));
        assert_eq!(due3, t0 + Duration::from_millis(30));

        // Small arrival jitter (3 ms behind `clock`) remains phase-locked to the 10 ms grid.
        let mut jitter_clock = t0 + Duration::from_millis(10);
        let due_jitter = schedule_iso_due(&mut jitter_clock, t0 + Duration::from_millis(13), 10);
        assert_eq!(due_jitter, t0 + Duration::from_millis(20));

        // Minor arrival slip (`now < clock + dur < now + 2 ms`) clamps to `now + 2 ms` instead of stalling.
        let mut slip_clock = t0 + Duration::from_millis(10);
        let due_slip = schedule_iso_due(&mut slip_clock, t0 + Duration::from_millis(19), 10);
        assert_eq!(due_slip, t0 + Duration::from_millis(21));

        // A 15 ms stall would put `clock + 10 ms` in the past; re-anchor to `now + 10 ms`.
        let mut stall_clock = t0 + Duration::from_millis(10);
        let after_stall = t0 + Duration::from_millis(25);
        let due_stall = schedule_iso_due(&mut stall_clock, after_stall, 10);
        assert_eq!(due_stall, after_stall + Duration::from_millis(10));
    }

    #[test]
    fn schedule_iso_urb_advances_start_frame_and_reanchors_on_gap() {
        let t0 = Instant::now();
        let mut clock = t0.checked_sub(Duration::from_secs(1)).unwrap_or(t0);
        let mut frame_cursor: Option<u32> = None;

        // First ASAP URB anchors to `now_frame`, subsequent pipelined URBs advance contiguously.
        let (due1, f1) = schedule_iso_urb(&mut clock, &mut frame_cursor, t0, 1000, 0, 10);
        let (due2, f2) = schedule_iso_urb(
            &mut clock,
            &mut frame_cursor,
            t0 + Duration::from_micros(100),
            1000,
            0,
            10,
        );
        let (due3, f3) = schedule_iso_urb(
            &mut clock,
            &mut frame_cursor,
            t0 + Duration::from_millis(10),
            1010,
            0,
            10,
        );
        assert_eq!((due1, f1), (t0 + Duration::from_millis(10), 1000));
        assert_eq!((due2, f2), (t0 + Duration::from_millis(20), 1010));
        assert_eq!((due3, f3), (t0 + Duration::from_millis(30), 1020));

        // Explicit non-zero incoming start_frame is preserved and updates the cursor.
        let (_, f_explicit) = schedule_iso_urb(
            &mut clock,
            &mut frame_cursor,
            t0 + Duration::from_millis(20),
            1020,
            5000,
            10,
        );
        assert_eq!(f_explicit, 5000);
        assert_eq!(frame_cursor, Some(5010));

        // After an idle gap (`next <= now`), ASAP start_frame re-anchors to the new `now_frame`.
        let after_gap = t0 + Duration::from_millis(200);
        let (due_gap, f_gap) =
            schedule_iso_urb(&mut clock, &mut frame_cursor, after_gap, 9000, 0, 10);
        assert_eq!((due_gap, f_gap), (after_gap + Duration::from_millis(10), 9000));
        assert_eq!(frame_cursor, Some(9010));
    }
}
