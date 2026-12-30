//! Wi-Fi NAN (Neighbor Awareness Networking, "Wi-Fi Aware") decoder, with
//! the drone Remote ID service picked out.
//!
//! ASTM F3411-22a and ASD-STAN EN 4709-002 let an unmanned aircraft
//! broadcast its Remote ID as a NAN *publish*: a Service Discovery Frame
//! (SDF) whose Service Descriptor attribute carries the service ID
//! `88-69-19-9D-92-09` (the first six bytes of SHA-256 of
//! `org.opendroneid.remoteid`) and, as its service info, one message
//! counter byte followed by an Open Drone ID message pack. The aircraft
//! also sends NAN synchronization beacons so that phones (Android's Wi-Fi
//! Aware stack) notice the cluster.
//!
//! This crate is the NAN layer only. It takes 802.11 management frames
//! (whole MPDUs, or just the frame body) and returns the NAN attributes;
//! [`NanFrame::remote_id`] hands out the Open Drone ID bytes for
//! `xng-odid` to decode. It does no I/O and has no dependency on the
//! capture layer, so the same code serves a monitor-mode adapter, a pcap
//! file and the SDR OFDM receiver.
//!
//! Unlike the reference receivers, parsing is tolerant: the Service
//! Descriptor may sit anywhere among the attributes, optional SDA fields
//! are honoured, cluster IDs other than the F3411 one are accepted, and a
//! frame cut short still yields what was complete. What a strict receiver
//! would have rejected is reported by [`conformance`] instead, so the
//! deviation is visible (and usable as a transmitter fingerprint) rather
//! than a silent drop.
//!
//! Without the default `std` feature this crate is `no_std` and holds only the
//! frame parsers, which is how the xng-mini firmware (`mini/`) uses it.
//!
//! Sources: see `PROVENANCE.md`. No code was copied from any of them.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::{format, string::String, vec::Vec};

use serde::Serialize;
#[cfg(feature = "std")]
use std::collections::HashMap;

pub mod pack;

/// Wi-Fi Alliance OUI, used by NAN public action frames and the NAN IE.
pub const WFA_OUI: [u8; 3] = [0x50, 0x6F, 0x9A];
/// OUI type of NAN (SDF public action frames and the beacon NAN IE).
pub const NAN_OUI_TYPE: u8 = 0x13;
/// OUI type of NAN Action Frames (NAF: ranging, data path, ...).
pub const NAF_OUI_TYPE: u8 = 0x18;
/// The NAN Network ID: destination address of multicast SDFs.
pub const NAN_NETWORK_ID: [u8; 6] = [0x51, 0x6F, 0x9A, 0x01, 0x00, 0x00];
/// The first four bytes of every NAN cluster ID (`50-6F-9A-01-xx-xx`).
pub const NAN_CLUSTER_PREFIX: [u8; 4] = [0x50, 0x6F, 0x9A, 0x01];
/// The cluster ID F3411 fixes for Remote ID.
pub const RID_CLUSTER_ID: [u8; 6] = [0x50, 0x6F, 0x9A, 0x01, 0x00, 0xFF];
/// NAN service name of broadcast Remote ID.
pub const RID_SERVICE_NAME: &str = "org.opendroneid.remoteid";
/// Service ID of [`RID_SERVICE_NAME`]: SHA-256 of the name, first 6 bytes.
pub const RID_SERVICE_ID: [u8; 6] = [0x88, 0x69, 0x19, 0x9D, 0x92, 0x09];

/// 2.4 GHz NAN discovery channel (channel 6).
pub const NAN_FREQ_2G4_HZ: u64 = 2_437_000_000;
/// 5 GHz NAN discovery channel in the upper band (channel 149).
pub const NAN_FREQ_5G_UPPER_HZ: u64 = 5_745_000_000;
/// 5 GHz NAN discovery channel in the lower band (channel 44), used where
/// channel 149 is not allowed. Channels 6 and 149 are confirmed by the
/// Remote ID references; channel 44 is from memory of the Wi-Fi Aware
/// specification and has not been re-checked against its text.
pub const NAN_FREQ_5G_LOWER_HZ: u64 = 5_220_000_000;
/// Every frequency NAN discovery (and so NAN Remote ID) uses.
pub const NAN_DISCOVERY_FREQS_HZ: [u64; 3] =
    [NAN_FREQ_2G4_HZ, NAN_FREQ_5G_UPPER_HZ, NAN_FREQ_5G_LOWER_HZ];

/// Public Action category.
pub const CATEGORY_PUBLIC_ACTION: u8 = 0x04;
/// Public Action: vendor specific.
pub const ACTION_VENDOR_SPECIFIC: u8 = 0x09;

const SUBTYPE_BEACON: u8 = 8;
const SUBTYPE_ACTION: u8 = 13;
const SUBTYPE_ACTION_NO_ACK: u8 = 14;

/// NAN attribute IDs this crate decodes or names.
pub mod attr {
    pub const MASTER_INDICATION: u8 = 0x00;
    pub const CLUSTER: u8 = 0x01;
    pub const SERVICE_ID_LIST: u8 = 0x02;
    pub const SERVICE_DESCRIPTOR: u8 = 0x03;
    pub const SERVICE_DESCRIPTOR_EXTENSION: u8 = 0x0E;
    pub const DEVICE_CAPABILITY: u8 = 0x0F;
    pub const VENDOR_SPECIFIC: u8 = 0xDD;
}

/// Why a frame is not a NAN frame this crate reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NanError {
    /// Fewer bytes than the fixed header needs.
    TooShort,
    /// Not a management frame of a subtype that carries NAN.
    NotManagement,
    /// An action frame of another category.
    NotPublicAction { category: u8 },
    /// A public action frame that is not vendor specific.
    NotVendorSpecific { action: u8 },
    /// Vendor specific, but not Wi-Fi Alliance NAN.
    NotNan { oui: [u8; 3], oui_type: u8 },
    /// A beacon with no NAN information element.
    NoNanElement,
}

impl core::fmt::Display for NanError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            NanError::TooShort => write!(f, "frame too short"),
            NanError::NotManagement => write!(f, "not a NAN-bearing management frame"),
            NanError::NotPublicAction { category } => {
                write!(f, "action category {category:#04x} is not public action")
            }
            NanError::NotVendorSpecific { action } => {
                write!(f, "public action {action:#04x} is not vendor specific")
            }
            NanError::NotNan { oui, oui_type } => write!(
                f,
                "vendor {:02x}-{:02x}-{:02x} type {oui_type:#04x} is not NAN",
                oui[0], oui[1], oui[2]
            ),
            NanError::NoNanElement => write!(f, "beacon carries no NAN element"),
        }
    }
}

impl core::error::Error for NanError {}

/// What kind of NAN frame was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameKind {
    /// Service Discovery Frame (publish / subscribe / follow-up).
    ServiceDiscovery,
    /// Synchronization beacon (512 TU interval).
    SyncBeacon,
    /// Discovery beacon (100 TU interval; any other interval lands here).
    DiscoveryBeacon,
}

impl FrameKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            FrameKind::ServiceDiscovery => "sdf",
            FrameKind::SyncBeacon => "sync_beacon",
            FrameKind::DiscoveryBeacon => "discovery_beacon",
        }
    }
}

/// The fixed fields of a beacon body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct BeaconInfo {
    /// TSF timestamp, microseconds.
    pub tsf: u64,
    /// Beacon interval in time units (1 TU = 1024 µs).
    pub interval_tu: u16,
    /// Capability information field.
    pub capability: u16,
}

/// Service Control type of a Service Descriptor (bits 0-1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceControlType {
    Publish,
    Subscribe,
    FollowUp,
    Reserved,
}

/// Service Descriptor attribute (ID 0x03).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceDescriptor {
    pub service_id: [u8; 6],
    pub instance_id: u8,
    pub requestor_instance_id: u8,
    /// Raw Service Control bitmap.
    pub control: u8,
    pub binding_bitmap: Option<u16>,
    pub matching_filter: Option<Vec<u8>>,
    pub service_response_filter: Option<Vec<u8>>,
    pub service_info: Option<Vec<u8>>,
    /// The attribute ended before a field it announced was complete; the
    /// affected field holds the bytes that were there.
    pub truncated: bool,
}

impl ServiceDescriptor {
    pub fn control_type(&self) -> ServiceControlType {
        match self.control & 0x03 {
            0 => ServiceControlType::Publish,
            1 => ServiceControlType::Subscribe,
            2 => ServiceControlType::FollowUp,
            _ => ServiceControlType::Reserved,
        }
    }

    pub fn is_remote_id(&self) -> bool {
        self.service_id == RID_SERVICE_ID
    }
}

/// Service Descriptor Extension attribute (ID 0x0E).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceDescriptorExt {
    pub instance_id: u8,
    /// Raw 16-bit control field.
    pub control: u16,
    pub range_limit: Option<u32>,
    pub service_update_indicator: Option<u8>,
    /// Extended service info (after its 2-byte length), when present.
    pub service_info: Option<Vec<u8>>,
}

/// One decoded NAN attribute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Attribute {
    MasterIndication {
        master_preference: u8,
        random_factor: u8,
    },
    Cluster {
        /// Address part of the anchor master rank.
        anchor_master_addr: [u8; 6],
        anchor_master_random_factor: u8,
        anchor_master_preference: u8,
        hop_count: u8,
        /// Anchor Master Beacon Transmission Time.
        ambtt: u32,
    },
    ServiceIdList(Vec<[u8; 6]>),
    ServiceDescriptor(ServiceDescriptor),
    ServiceDescriptorExt(ServiceDescriptorExt),
    /// Any attribute this crate does not take apart.
    Other { id: u8, data: Vec<u8> },
}

impl Attribute {
    pub fn id(&self) -> u8 {
        match self {
            Attribute::MasterIndication { .. } => attr::MASTER_INDICATION,
            Attribute::Cluster { .. } => attr::CLUSTER,
            Attribute::ServiceIdList(_) => attr::SERVICE_ID_LIST,
            Attribute::ServiceDescriptor(_) => attr::SERVICE_DESCRIPTOR,
            Attribute::ServiceDescriptorExt(_) => attr::SERVICE_DESCRIPTOR_EXTENSION,
            Attribute::Other { id, .. } => *id,
        }
    }
}

/// A NAN frame: its kind and attributes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NanFrame {
    pub kind: FrameKind,
    /// Beacon fixed fields (beacons only).
    pub beacon: Option<BeaconInfo>,
    pub attributes: Vec<Attribute>,
    /// The attribute list ran past the end of the frame: the last
    /// attribute was cut short (decoded from what was there) or dropped.
    pub truncated: bool,
}

/// The Remote ID service found in a NAN frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteIdService<'a> {
    /// Message counter, the first byte of the service info. It increases
    /// by one per transmitted frame and wraps at 255.
    pub message_counter: u8,
    /// Open Drone ID bytes after the counter: normally a message pack
    /// (first byte `0xF_`). Give this to `xng_odid::parse_messages`.
    pub odid: &'a [u8],
    pub instance_id: u8,
    /// Service update indicator from the matching extension attribute.
    pub service_update_indicator: Option<u8>,
}

impl NanFrame {
    /// Every Service Descriptor in the frame, in order.
    pub fn service_descriptors(&self) -> impl Iterator<Item = &ServiceDescriptor> {
        self.attributes.iter().filter_map(|a| match a {
            Attribute::ServiceDescriptor(s) => Some(s),
            _ => None,
        })
    }

    /// The extension attribute for a service instance.
    pub fn extension_for(&self, instance_id: u8) -> Option<&ServiceDescriptorExt> {
        self.attributes.iter().find_map(|a| match a {
            Attribute::ServiceDescriptorExt(e) if e.instance_id == instance_id => Some(e),
            _ => None,
        })
    }

    /// The Remote ID service descriptor, if this frame publishes one.
    pub fn remote_id_descriptor(&self) -> Option<&ServiceDescriptor> {
        self.service_descriptors().find(|s| s.is_remote_id())
    }

    /// The Remote ID payload: counter plus Open Drone ID bytes. `None`
    /// when the frame has no Remote ID service, or the service carries no
    /// service info beyond the counter.
    pub fn remote_id(&self) -> Option<RemoteIdService<'_>> {
        let sd = self
            .service_descriptors()
            .find(|s| s.is_remote_id() && s.service_info.as_ref().is_some_and(|i| i.len() > 1))?;
        let info = sd.service_info.as_ref()?;
        Some(RemoteIdService {
            message_counter: info[0],
            odid: &info[1..],
            instance_id: sd.instance_id,
            service_update_indicator: self
                .extension_for(sd.instance_id)
                .and_then(|e| e.service_update_indicator),
        })
    }

    /// True when a beacon's Service ID List advertises Remote ID. An
    /// aircraft's sync beacons carry this, so it marks a Remote ID
    /// transmitter even when its SDFs were not heard.
    pub fn advertises_remote_id(&self) -> bool {
        self.remote_id_descriptor().is_some()
            || self.attributes.iter().any(|a| match a {
                Attribute::ServiceIdList(ids) => ids.contains(&RID_SERVICE_ID),
                _ => false,
            })
    }

    /// Master preference from the Master Indication attribute.
    pub fn master_preference(&self) -> Option<u8> {
        self.attributes.iter().find_map(|a| match a {
            Attribute::MasterIndication { master_preference, .. } => Some(*master_preference),
            _ => None,
        })
    }
}

/// True for a NAN cluster ID (`50-6F-9A-01-xx-xx`).
pub fn is_nan_cluster_id(addr: &[u8; 6]) -> bool {
    addr[..4] == NAN_CLUSTER_PREFIX
}

/// Cheap test on a management frame body: is this a NAN SDF? Lets a
/// capture loop skip everything else without allocating.
pub fn is_nan_sdf_body(body: &[u8]) -> bool {
    body.len() >= 6
        && body[0] == CATEGORY_PUBLIC_ACTION
        && body[1] == ACTION_VENDOR_SPECIFIC
        && body[2..5] == WFA_OUI
        && body[5] == NAN_OUI_TYPE
}

/// Parse the body of an Action or Action No Ack frame (the bytes after
/// the 24-byte management header) as a NAN Service Discovery Frame.
pub fn parse_action_body(body: &[u8]) -> Result<NanFrame, NanError> {
    if body.len() < 6 {
        return Err(NanError::TooShort);
    }
    if body[0] != CATEGORY_PUBLIC_ACTION {
        return Err(NanError::NotPublicAction { category: body[0] });
    }
    if body[1] != ACTION_VENDOR_SPECIFIC {
        return Err(NanError::NotVendorSpecific { action: body[1] });
    }
    let oui = [body[2], body[3], body[4]];
    if oui != WFA_OUI || body[5] != NAN_OUI_TYPE {
        return Err(NanError::NotNan { oui, oui_type: body[5] });
    }
    let (attributes, truncated) = parse_attributes(&body[6..]);
    Ok(NanFrame {
        kind: FrameKind::ServiceDiscovery,
        beacon: None,
        attributes,
        truncated,
    })
}

/// Parse the body of a Beacon frame (timestamp, interval, capability, then
/// information elements) as a NAN beacon. Attributes of every NAN element
/// in the beacon are concatenated.
pub fn parse_beacon_body(body: &[u8]) -> Result<NanFrame, NanError> {
    if body.len() < 12 {
        return Err(NanError::TooShort);
    }
    let tsf = u64::from_le_bytes(body[0..8].try_into().unwrap());
    let interval_tu = u16::from_le_bytes([body[8], body[9]]);
    let capability = u16::from_le_bytes([body[10], body[11]]);
    let mut attributes = Vec::new();
    let mut truncated = false;
    let mut found = false;
    let mut ies = &body[12..];
    while ies.len() >= 2 {
        let (id, len) = (ies[0], ies[1] as usize);
        let end = (2 + len).min(ies.len());
        let data = &ies[2..end];
        if id == 0xDD && data.len() >= 4 && data[..3] == WFA_OUI && data[3] == NAN_OUI_TYPE {
            found = true;
            let (a, t) = parse_attributes(&data[4..]);
            attributes.extend(a);
            truncated |= t || end < 2 + len;
        }
        ies = &ies[end..];
    }
    if !found {
        return Err(NanError::NoNanElement);
    }
    Ok(NanFrame {
        kind: if interval_tu == 512 {
            FrameKind::SyncBeacon
        } else {
            FrameKind::DiscoveryBeacon
        },
        beacon: Some(BeaconInfo { tsf, interval_tu, capability }),
        attributes,
        truncated,
    })
}

/// The addressing of an 802.11 management frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MgmtHeader {
    /// Management subtype (8 beacon, 13 action, 14 action no ack).
    pub subtype: u8,
    /// Destination address.
    pub addr1: [u8; 6],
    /// Transmitter address.
    pub addr2: [u8; 6],
    /// BSSID; for NAN, the cluster ID.
    pub addr3: [u8; 6],
    /// Sequence number (12 bits).
    pub seq: u16,
    /// Offset of the frame body in the MPDU.
    pub body_offset: usize,
}

/// Read the management header of an MPDU (from Frame Control, FCS already
/// removed). `None` for anything that is not a management frame.
pub fn parse_mgmt_header(mpdu: &[u8]) -> Option<MgmtHeader> {
    if mpdu.len() < 24 {
        return None;
    }
    let fc0 = mpdu[0];
    // Protocol version 0, type 0 (management).
    if fc0 & 0x0F != 0 {
        return None;
    }
    let fc1 = mpdu[1];
    // The Order bit on a management frame means an HT Control field follows.
    let body_offset = if fc1 & 0x80 != 0 { 28 } else { 24 };
    if mpdu.len() < body_offset {
        return None;
    }
    Some(MgmtHeader {
        subtype: fc0 >> 4,
        addr1: mpdu[4..10].try_into().unwrap(),
        addr2: mpdu[10..16].try_into().unwrap(),
        addr3: mpdu[16..22].try_into().unwrap(),
        seq: u16::from_le_bytes([mpdu[22], mpdu[23]]) >> 4,
        body_offset,
    })
}

/// Parse a whole MPDU (from Frame Control, FCS removed): a NAN SDF or a
/// NAN beacon, with its addressing.
pub fn parse_mpdu(mpdu: &[u8]) -> Result<(MgmtHeader, NanFrame), NanError> {
    let hdr = parse_mgmt_header(mpdu).ok_or(if mpdu.len() < 24 {
        NanError::TooShort
    } else {
        NanError::NotManagement
    })?;
    // A protected frame body is ciphertext; NAN discovery is never protected.
    if mpdu[1] & 0x40 != 0 {
        return Err(NanError::NotManagement);
    }
    let body = &mpdu[hdr.body_offset..];
    let frame = match hdr.subtype {
        SUBTYPE_ACTION | SUBTYPE_ACTION_NO_ACK => parse_action_body(body)?,
        SUBTYPE_BEACON => parse_beacon_body(body)?,
        _ => return Err(NanError::NotManagement),
    };
    Ok((hdr, frame))
}

/// Walk a NAN attribute list: ID (1), length (2, little endian), body.
/// Returns the attributes and whether the list was cut short.
pub fn parse_attributes(mut buf: &[u8]) -> (Vec<Attribute>, bool) {
    let mut out = Vec::new();
    let mut truncated = false;
    while !buf.is_empty() {
        if buf.len() < 3 {
            truncated = true;
            break;
        }
        let id = buf[0];
        let len = u16::from_le_bytes([buf[1], buf[2]]) as usize;
        let avail = buf.len() - 3;
        let take = len.min(avail);
        let cut = take < len;
        let body = &buf[3..3 + take];
        buf = &buf[3 + take..];
        truncated |= cut;
        match parse_attribute(id, body, cut) {
            Some(a) => out.push(a),
            // A fixed-layout attribute that is too short to read.
            None => truncated = true,
        }
    }
    (out, truncated)
}

fn parse_attribute(id: u8, b: &[u8], cut: bool) -> Option<Attribute> {
    Some(match id {
        attr::MASTER_INDICATION => {
            if b.len() < 2 {
                return None;
            }
            Attribute::MasterIndication { master_preference: b[0], random_factor: b[1] }
        }
        attr::CLUSTER => {
            if b.len() < 13 {
                return None;
            }
            Attribute::Cluster {
                anchor_master_addr: b[0..6].try_into().unwrap(),
                anchor_master_random_factor: b[6],
                anchor_master_preference: b[7],
                hop_count: b[8],
                ambtt: u32::from_le_bytes(b[9..13].try_into().unwrap()),
            }
        }
        attr::SERVICE_ID_LIST => Attribute::ServiceIdList(
            b.chunks_exact(6).map(|c| c.try_into().unwrap()).collect(),
        ),
        attr::SERVICE_DESCRIPTOR => Attribute::ServiceDescriptor(parse_sda(b, cut)?),
        attr::SERVICE_DESCRIPTOR_EXTENSION => Attribute::ServiceDescriptorExt(parse_sdea(b)?),
        _ => Attribute::Other { id, data: b.to_vec() },
    })
}

/// A cursor that hands out as much of a requested field as is there.
struct Cur<'a> {
    b: &'a [u8],
    short: bool,
}

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> &'a [u8] {
        let k = n.min(self.b.len());
        self.short |= k < n;
        let (head, tail) = self.b.split_at(k);
        self.b = tail;
        head
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).first().copied()
    }
}

fn parse_sda(b: &[u8], cut: bool) -> Option<ServiceDescriptor> {
    if b.len() < 9 {
        return None;
    }
    let control = b[8];
    let mut c = Cur { b: &b[9..], short: false };
    let mut sd = ServiceDescriptor {
        service_id: b[0..6].try_into().unwrap(),
        instance_id: b[6],
        requestor_instance_id: b[7],
        control,
        binding_bitmap: None,
        matching_filter: None,
        service_response_filter: None,
        service_info: None,
        truncated: false,
    };
    // Optional fields follow in this fixed order, each announced by a
    // Service Control bit.
    if control & 0x40 != 0 {
        let v = c.take(2);
        if v.len() == 2 {
            sd.binding_bitmap = Some(u16::from_le_bytes([v[0], v[1]]));
        }
    }
    if control & 0x04 != 0 {
        if let Some(n) = c.u8() {
            sd.matching_filter = Some(c.take(n as usize).to_vec());
        }
    }
    if control & 0x08 != 0 {
        if let Some(n) = c.u8() {
            sd.service_response_filter = Some(c.take(n as usize).to_vec());
        }
    }
    if control & 0x10 != 0 {
        if let Some(n) = c.u8() {
            sd.service_info = Some(c.take(n as usize).to_vec());
        }
    }
    sd.truncated = cut || c.short;
    Some(sd)
}

fn parse_sdea(b: &[u8]) -> Option<ServiceDescriptorExt> {
    if b.len() < 3 {
        return None;
    }
    let control = u16::from_le_bytes([b[1], b[2]]);
    let mut c = Cur { b: &b[3..], short: false };
    let mut e = ServiceDescriptorExt {
        instance_id: b[0],
        control,
        range_limit: None,
        service_update_indicator: None,
        service_info: None,
    };
    if control & 0x0100 != 0 {
        let v = c.take(4);
        if v.len() == 4 {
            e.range_limit = Some(u32::from_le_bytes(v.try_into().unwrap()));
        }
    }
    if control & 0x0200 != 0 {
        e.service_update_indicator = c.u8();
    }
    if c.b.len() >= 2 {
        let n = u16::from_le_bytes([c.b[0], c.b[1]]) as usize;
        c.take(2);
        e.service_info = Some(c.take(n).to_vec());
    }
    Some(e)
}

/// What is known about how a frame arrived, for [`conformance`] and
/// [`link_json`]. Every radio field is optional: a pcap without radiotap
/// knows none of them.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RxInfo {
    pub frequency_hz: Option<u64>,
    /// PHY rate in kbit/s (1000 = 1 Mbit/s DSSS, 6000 = 6 Mbit/s OFDM).
    pub rate_kbps: Option<u32>,
}

/// A way a Remote ID NAN frame departs from ASTM F3411-22a / the Wi-Fi
/// Aware specification. Strict receivers drop frames for some of these;
/// xng decodes them and reports the deviation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Anomaly {
    /// SDF not addressed to the NAN Network ID `51-6F-9A-01-00-00`.
    DestinationNotNanNetworkId,
    /// Address 3 is not a NAN cluster ID at all.
    Addr3NotClusterId,
    /// A NAN cluster ID, but not the `50-6F-9A-01-00-FF` F3411 fixes.
    ClusterIdNotF3411,
    /// Service instance ID other than 1.
    InstanceIdNotOne,
    /// Service Control other than `0x10` (publish, service info present).
    ServiceControlNotPublishInfo,
    /// No Service Descriptor Extension for the Remote ID instance.
    ExtensionMissing,
    /// Extension control other than `0x0200`.
    ExtensionControlUnexpected,
    /// Service update indicator differs from the message counter.
    UpdateIndicatorNotCounter,
    /// Sent with Action No Ack instead of Action.
    ActionNoAck,
    /// Heard off the NAN discovery channels (6, 44, 149).
    OffDiscoveryChannel,
    /// Sent at a DSSS/CCK rate (1, 2, 5.5 or 11 Mbit/s). NAN devices are
    /// understood to use OFDM rates, but that rule has not been checked
    /// against the Wi-Fi Aware specification text (see PROVENANCE.md), and
    /// the one public sample capture is sent at 1 Mbit/s. Treat this as a
    /// transmitter trait, not as proof of a violation.
    NonOfdmRate,
    /// The service info does not hold a well-formed message pack.
    MalformedPack,
    /// Bytes follow the message pack inside the service info.
    TrailingBytes,
    /// The frame or the Service Descriptor was cut short.
    Truncated,
}

/// Check a NAN frame carrying Remote ID against the rules F3411 sets for
/// it. Returns nothing for frames without the Remote ID service.
pub fn conformance(hdr: &MgmtHeader, frame: &NanFrame, rx: &RxInfo) -> Vec<Anomaly> {
    let mut out = Vec::new();
    if !frame.advertises_remote_id() {
        return out;
    }
    if !is_nan_cluster_id(&hdr.addr3) {
        out.push(Anomaly::Addr3NotClusterId);
    } else if hdr.addr3 != RID_CLUSTER_ID {
        out.push(Anomaly::ClusterIdNotF3411);
    }
    if let Some(f) = rx.frequency_hz {
        if !NAN_DISCOVERY_FREQS_HZ.contains(&f) {
            out.push(Anomaly::OffDiscoveryChannel);
        }
    }
    if rx.rate_kbps.is_some_and(|r| matches!(r, 1000 | 2000 | 5500 | 11000)) {
        out.push(Anomaly::NonOfdmRate);
    }
    if frame.truncated {
        out.push(Anomaly::Truncated);
    }
    let Some(sd) = frame.remote_id_descriptor() else {
        return out;
    };
    if frame.kind == FrameKind::ServiceDiscovery {
        if hdr.addr1 != NAN_NETWORK_ID {
            out.push(Anomaly::DestinationNotNanNetworkId);
        }
        if hdr.subtype == SUBTYPE_ACTION_NO_ACK {
            out.push(Anomaly::ActionNoAck);
        }
    }
    if sd.instance_id != 1 {
        out.push(Anomaly::InstanceIdNotOne);
    }
    if sd.control != 0x10 {
        out.push(Anomaly::ServiceControlNotPublishInfo);
    }
    if sd.truncated && !frame.truncated {
        out.push(Anomaly::Truncated);
    }
    let counter = sd.service_info.as_ref().and_then(|i| i.first().copied());
    match frame.extension_for(sd.instance_id) {
        None => out.push(Anomaly::ExtensionMissing),
        Some(e) => {
            if e.control != 0x0200 {
                out.push(Anomaly::ExtensionControlUnexpected);
            }
            if let (Some(u), Some(c)) = (e.service_update_indicator, counter) {
                if u != c {
                    out.push(Anomaly::UpdateIndicatorNotCounter);
                }
            }
        }
    }
    match sd.service_info.as_deref() {
        Some(info) if info.len() > 1 => match pack::summarize(&info[1..]) {
            Ok(s) if s.trailing > 0 => out.push(Anomaly::TrailingBytes),
            Ok(_) => {}
            Err(_) => out.push(Anomaly::MalformedPack),
        },
        _ => out.push(Anomaly::MalformedPack),
    }
    out
}

/// `aa:bb:cc:dd:ee:ff`.
pub fn mac_string(a: &[u8; 6]) -> String {
    a.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
}

#[cfg(feature = "std")]
fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(feature = "std")]
/// The NAN link metadata of a frame as JSON, for the `link` object of a
/// drone message's details: what kind of NAN frame it was, the cluster,
/// the service fields, and any [`Anomaly`] found.
pub fn link_json(hdr: &MgmtHeader, frame: &NanFrame, rx: &RxInfo) -> serde_json::Value {
    use serde_json::{json, Map, Value};
    let mut m = Map::new();
    m.insert("phy".into(), json!("wifi-nan"));
    m.insert("frame".into(), json!(frame.kind.as_str()));
    m.insert("cluster_id".into(), json!(mac_string(&hdr.addr3)));
    m.insert("destination".into(), json!(mac_string(&hdr.addr1)));
    m.insert("seq".into(), json!(hdr.seq));
    if let Some(f) = rx.frequency_hz {
        m.insert("frequency_hz".into(), json!(f));
        if let Some(ch) = channel_of(f) {
            m.insert("channel".into(), json!(ch));
        }
    }
    if let Some(r) = rx.rate_kbps {
        m.insert("rate_kbps".into(), json!(r));
    }
    if let Some(b) = &frame.beacon {
        m.insert("beacon_interval_tu".into(), json!(b.interval_tu));
    }
    for a in &frame.attributes {
        match a {
            Attribute::MasterIndication { master_preference, random_factor } => {
                m.insert("master_preference".into(), json!(master_preference));
                m.insert("random_factor".into(), json!(random_factor));
            }
            Attribute::Cluster { anchor_master_addr, hop_count, ambtt, .. } => {
                m.insert("anchor_master".into(), json!(mac_string(anchor_master_addr)));
                m.insert("hop_count".into(), json!(hop_count));
                m.insert("ambtt".into(), json!(ambtt));
            }
            _ => {}
        }
    }
    if let Some(sd) = frame.remote_id_descriptor() {
        m.insert("instance_id".into(), json!(sd.instance_id));
        m.insert("service_control".into(), json!(sd.control));
        if let Some(e) = frame.extension_for(sd.instance_id) {
            if let Some(u) = e.service_update_indicator {
                m.insert("service_update_indicator".into(), json!(u));
            }
        }
    }
    // Services published next to Remote ID (or instead of it).
    let others: Vec<Value> = frame
        .service_descriptors()
        .filter(|s| !s.is_remote_id())
        .map(|s| json!(hex(&s.service_id)))
        .collect();
    if !others.is_empty() {
        m.insert("other_services".into(), Value::Array(others));
    }
    let anomalies = conformance(hdr, frame, rx);
    if !anomalies.is_empty() {
        m.insert("anomalies".into(), json!(anomalies));
    }
    Value::Object(m)
}

/// Wi-Fi channel number of a center frequency in the 2.4 and 5 GHz bands.
pub fn channel_of(frequency_hz: u64) -> Option<u16> {
    let mhz = frequency_hz / 1_000_000;
    match mhz {
        2412..=2472 if (mhz - 2407) % 5 == 0 => Some(((mhz - 2407) / 5) as u16),
        2484 => Some(14),
        5180..=5885 if (mhz - 5000) % 5 == 0 => Some(((mhz - 5000) / 5) as u16),
        _ => None,
    }
}

/// What a message counter says about the frames between two receptions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CounterEvent {
    /// First frame from this sender.
    First,
    /// The counter advanced by one: nothing was missed.
    Next,
    /// Same counter as the last frame: a retransmission, or the same
    /// frame heard twice.
    Repeat,
    /// The counter jumped: this many frames in between were not heard.
    Missed(u8),
}

#[cfg(feature = "std")]
/// Per-sender reception statistics from the message counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SenderStats {
    pub received: u64,
    pub repeats: u64,
    pub missed: u64,
}

#[cfg(feature = "std")]
impl SenderStats {
    /// Share of transmitted frames that were heard, 0.0 to 1.0.
    pub fn reception_ratio(&self) -> f64 {
        let unique = self.received - self.repeats;
        let sent = unique + self.missed;
        if sent == 0 {
            1.0
        } else {
            unique as f64 / sent as f64
        }
    }
}

#[cfg(feature = "std")]
/// Follows each sender's message counter to tell repeats from new frames
/// and count the frames that were missed.
#[derive(Debug, Default)]
pub struct CounterTracker {
    senders: HashMap<[u8; 6], (u8, SenderStats)>,
}

#[cfg(feature = "std")]
impl CounterTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a frame from `sender` with message counter `counter`.
    pub fn observe(&mut self, sender: [u8; 6], counter: u8) -> CounterEvent {
        match self.senders.get_mut(&sender) {
            None => {
                let stats = SenderStats { received: 1, ..Default::default() };
                self.senders.insert(sender, (counter, stats));
                CounterEvent::First
            }
            Some((last, stats)) => {
                stats.received += 1;
                let delta = counter.wrapping_sub(*last);
                *last = counter;
                match delta {
                    0 => {
                        stats.repeats += 1;
                        CounterEvent::Repeat
                    }
                    1 => CounterEvent::Next,
                    d => {
                        stats.missed += (d - 1) as u64;
                        CounterEvent::Missed(d - 1)
                    }
                }
            }
        }
    }

    pub fn stats(&self, sender: &[u8; 6]) -> Option<SenderStats> {
        self.senders.get(sender).map(|(_, s)| *s)
    }

    /// Forget a sender (when its track expires).
    pub fn forget(&mut self, sender: &[u8; 6]) {
        self.senders.remove(sender);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sda_optional_fields_in_order() {
        // control 0x5C: binding bitmap, matching filter, SRF, service info.
        let mut b = vec![1, 2, 3, 4, 5, 6, 7, 0, 0x5C];
        b.extend([0x34, 0x12]); // binding bitmap
        b.extend([2, 0xAA, 0xBB]); // matching filter
        b.extend([1, 0xCC]); // SRF
        b.extend([3, 9, 8, 7]); // service info
        let sd = parse_sda(&b, false).unwrap();
        assert_eq!(sd.binding_bitmap, Some(0x1234));
        assert_eq!(sd.matching_filter.as_deref(), Some(&[0xAA, 0xBB][..]));
        assert_eq!(sd.service_response_filter.as_deref(), Some(&[0xCC][..]));
        assert_eq!(sd.service_info.as_deref(), Some(&[9, 8, 7][..]));
        assert!(!sd.truncated);
        assert_eq!(sd.control_type(), ServiceControlType::Publish);
    }

    #[test]
    fn sda_service_info_cut_short_keeps_what_is_there() {
        let b = [1, 2, 3, 4, 5, 6, 1, 0, 0x10, 10, 0xA, 0xB];
        let sd = parse_sda(&b, false).unwrap();
        assert_eq!(sd.service_info.as_deref(), Some(&[0xA, 0xB][..]));
        assert!(sd.truncated);
    }

    #[test]
    fn sdea_range_limit_and_update_indicator() {
        let b = [1, 0x00, 0x03, 1, 2, 3, 4, 0x42];
        let e = parse_sdea(&b).unwrap();
        assert_eq!(e.range_limit, Some(0x04030201));
        assert_eq!(e.service_update_indicator, Some(0x42));
        assert_eq!(e.service_info, None);
    }

    #[test]
    fn attribute_list_overrun_is_flagged_not_fatal() {
        // A master indication, then an attribute claiming 100 bytes.
        let b = [0x00, 2, 0, 0xFE, 0xEA, 0x7F, 100, 0, 1, 2];
        let (attrs, truncated) = parse_attributes(&b);
        assert!(truncated);
        assert_eq!(attrs.len(), 2);
        assert_eq!(attrs[1], Attribute::Other { id: 0x7F, data: vec![1, 2] });
    }

    #[test]
    fn counter_tracker_counts_missed_and_repeats() {
        let mut t = CounterTracker::new();
        let s = [1; 6];
        assert_eq!(t.observe(s, 254), CounterEvent::First);
        assert_eq!(t.observe(s, 255), CounterEvent::Next);
        assert_eq!(t.observe(s, 0), CounterEvent::Next);
        assert_eq!(t.observe(s, 0), CounterEvent::Repeat);
        assert_eq!(t.observe(s, 4), CounterEvent::Missed(3));
        let st = t.stats(&s).unwrap();
        assert_eq!((st.received, st.repeats, st.missed), (5, 1, 3));
        assert!((st.reception_ratio() - 4.0 / 7.0).abs() < 1e-9);
    }

    #[test]
    fn channels() {
        assert_eq!(channel_of(NAN_FREQ_2G4_HZ), Some(6));
        assert_eq!(channel_of(NAN_FREQ_5G_UPPER_HZ), Some(149));
        assert_eq!(channel_of(NAN_FREQ_5G_LOWER_HZ), Some(44));
        assert_eq!(channel_of(868_000_000), None);
    }

    #[test]
    fn errors_name_the_mismatch() {
        assert_eq!(parse_action_body(&[4, 9, 0x50]), Err(NanError::TooShort));
        assert_eq!(
            parse_action_body(&[5, 9, 0x50, 0x6F, 0x9A, 0x13]),
            Err(NanError::NotPublicAction { category: 5 })
        );
        assert_eq!(
            parse_action_body(&[4, 9, 0x50, 0x6F, 0x9A, 0x09]),
            Err(NanError::NotNan { oui: WFA_OUI, oui_type: 0x09 })
        );
    }
}
