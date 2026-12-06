use plink_dap::PodConfig;

pub const USBIP_VERSION: u16 = 0x0111;
pub const OP_REQ_DEVLIST: u16 = 0x8005;
pub const OP_REP_DEVLIST: u16 = 0x0005;
pub const OP_REQ_IMPORT: u16 = 0x8003;
pub const OP_REP_IMPORT: u16 = 0x0003;

pub const USBIP_CMD_SUBMIT: u32 = 1;
pub const USBIP_CMD_UNLINK: u32 = 2;
pub const USBIP_RET_SUBMIT: u32 = 3;
pub const USBIP_RET_UNLINK: u32 = 4;

#[derive(Debug, Clone)]
pub struct PodSpec {
    pub cfg: PodConfig,
    pub bus_id: &'static str,
    pub busnum: u32,
    pub devnum: u32,
    pub bcd_device: u16,
    pub has_cdc: bool,
    pub lock_name: &'static str,
    pub usb_lock_name: &'static str,
}

pub const PODS: [PodSpec; 3] = [
    PodSpec {
        cfg: PodConfig {
            index: 0,
            hw_base: plink_hal::swd::SWD_HW_BASE_POD0,
            product: "Plink SWD1 CMSIS-DAP",
            serial: "PLINK-SWD1-0001",
        },
        bus_id: "1-1",
        busnum: 1,
        devnum: 2,
        bcd_device: 0x0204,
        has_cdc: true,
        lock_name: "pod1",
        usb_lock_name: "usb-pod1",
    },
    PodSpec {
        cfg: PodConfig {
            index: 1,
            hw_base: plink_hal::swd::SWD_HW_BASE_POD1,
            product: "Plink SWD2 CMSIS-DAP",
            serial: "PLINK-SWD2-0001",
        },
        bus_id: "1-2",
        busnum: 1,
        devnum: 3,
        bcd_device: 0x0202,
        has_cdc: false,
        lock_name: "pod2",
        usb_lock_name: "usb-pod2",
    },
    PodSpec {
        cfg: PodConfig {
            index: 2,
            hw_base: plink_hal::swd::SWD_HW_BASE_POD2,
            product: "Plink SWD3 CMSIS-DAP",
            serial: "PLINK-SWD3-0001",
        },
        bus_id: "1-3",
        busnum: 1,
        devnum: 4,
        bcd_device: 0x0202,
        has_cdc: false,
        lock_name: "pod3",
        usb_lock_name: "usb-pod3",
    },
];

#[derive(Debug, Clone, Copy)]
pub struct CmdSubmit {
    pub seqnum: u32,
    pub devid: u32,
    pub direction: u32,
    pub ep: u32,
    pub transfer_buffer_length: u32,
    pub setup: [u8; 8],
}

#[derive(Debug, Clone, Copy)]
pub struct CmdUnlink {
    pub seqnum: u32,
    pub devid: u32,
    pub direction: u32,
    pub ep: u32,
    pub seqnum_urb: u32,
}

pub fn parse_cmd_submit(hdr: &[u8; 48]) -> CmdSubmit {
    CmdSubmit {
        seqnum: u32::from_be_bytes(hdr[4..8].try_into().unwrap()),
        devid: u32::from_be_bytes(hdr[8..12].try_into().unwrap()),
        direction: u32::from_be_bytes(hdr[12..16].try_into().unwrap()),
        ep: u32::from_be_bytes(hdr[16..20].try_into().unwrap()),
        transfer_buffer_length: u32::from_be_bytes(hdr[24..28].try_into().unwrap()),
        setup: hdr[40..48].try_into().unwrap(),
    }
}

pub fn parse_cmd_unlink(hdr: &[u8; 48]) -> CmdUnlink {
    CmdUnlink {
        seqnum: u32::from_be_bytes(hdr[4..8].try_into().unwrap()),
        devid: u32::from_be_bytes(hdr[8..12].try_into().unwrap()),
        direction: u32::from_be_bytes(hdr[12..16].try_into().unwrap()),
        ep: u32::from_be_bytes(hdr[16..20].try_into().unwrap()),
        seqnum_urb: u32::from_be_bytes(hdr[20..24].try_into().unwrap()),
    }
}

pub fn build_ret_submit(
    seqnum: u32,
    devid: u32,
    direction: u32,
    ep: u32,
    status: i32,
    actual_length: u32,
) -> [u8; 48] {
    let mut out = [0u8; 48];
    out[0..4].copy_from_slice(&USBIP_RET_SUBMIT.to_be_bytes());
    out[4..8].copy_from_slice(&seqnum.to_be_bytes());
    out[8..12].copy_from_slice(&devid.to_be_bytes());
    out[12..16].copy_from_slice(&direction.to_be_bytes());
    out[16..20].copy_from_slice(&ep.to_be_bytes());
    out[20..24].copy_from_slice(&status.to_be_bytes());
    out[24..28].copy_from_slice(&actual_length.to_be_bytes());
    out
}

pub fn build_ret_unlink(seqnum: u32, devid: u32, direction: u32, ep: u32, status: i32) -> [u8; 48] {
    let mut out = [0u8; 48];
    out[0..4].copy_from_slice(&USBIP_RET_UNLINK.to_be_bytes());
    out[4..8].copy_from_slice(&seqnum.to_be_bytes());
    out[8..12].copy_from_slice(&devid.to_be_bytes());
    out[12..16].copy_from_slice(&direction.to_be_bytes());
    out[16..20].copy_from_slice(&ep.to_be_bytes());
    out[20..24].copy_from_slice(&status.to_be_bytes());
    out
}

fn push_fixed_str(buf: &mut Vec<u8>, s: &str, len: usize) {
    let bytes = s.as_bytes();
    let n = bytes.len().min(len.saturating_sub(1));
    buf.extend_from_slice(&bytes[..n]);
    buf.resize(buf.len() + (len - n), 0);
}

fn push_devlist_device(buf: &mut Vec<u8>, pod: &PodSpec) {
    let path = format!("/sys/devices/pci0000:00/0000:00:01.0/usb1/{}", pod.bus_id);
    push_fixed_str(buf, &path, 256);
    push_fixed_str(buf, pod.bus_id, 32);
    buf.extend_from_slice(&pod.busnum.to_be_bytes());
    buf.extend_from_slice(&pod.devnum.to_be_bytes());
    buf.extend_from_slice(&3u32.to_be_bytes()); // USB_SPEED_HIGH
    buf.extend_from_slice(&0x0D28u16.to_be_bytes());
    buf.extend_from_slice(&0x0204u16.to_be_bytes());
    buf.extend_from_slice(&pod.bcd_device.to_be_bytes());
    if pod.has_cdc {
        buf.extend_from_slice(&[0xEF, 0x02, 0x01, 1, 1, 5]);
    } else {
        buf.extend_from_slice(&[0x00, 0x00, 0x00, 1, 1, 1]);
    }
}

pub fn build_op_rep_devlist() -> Vec<u8> {
    let mut out = Vec::with_capacity(1024);
    out.extend_from_slice(&USBIP_VERSION.to_be_bytes());
    out.extend_from_slice(&OP_REP_DEVLIST.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&(PODS.len() as u32).to_be_bytes());
    for pod in &PODS {
        push_devlist_device(&mut out, pod);
        out.extend_from_slice(&[0xFF, 0x00, 0x00, 0x00]);
        if pod.has_cdc {
            out.extend_from_slice(&[0x02, 0x02, 0x01, 0x00]); // CDC0 comm
            out.extend_from_slice(&[0x0A, 0x00, 0x00, 0x00]); // CDC0 data
            out.extend_from_slice(&[0x02, 0x02, 0x01, 0x00]); // CDC1 comm
            out.extend_from_slice(&[0x0A, 0x00, 0x00, 0x00]); // CDC1 data
        }
    }
    out
}

pub fn build_op_rep_import(pod: Option<&PodSpec>, status: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(320);
    out.extend_from_slice(&USBIP_VERSION.to_be_bytes());
    out.extend_from_slice(&OP_REP_IMPORT.to_be_bytes());
    out.extend_from_slice(&status.to_be_bytes());
    if let (Some(p), 0) = (pod, status) {
        push_devlist_device(&mut out, p);
    }
    out
}

pub fn device_descriptor(pod: &PodSpec) -> Vec<u8> {
    let bcd = pod.bcd_device.to_le_bytes();
    let (cls, sub, proto) = if pod.has_cdc {
        (0xEF, 0x02, 0x01)
    } else {
        (0x00, 0x00, 0x00)
    };
    vec![
        18, 0x01, // bLength, DEVICE
        0x10, 0x02, // bcdUSB 2.10
        cls, sub, proto, 64, // class, sub, proto, bMaxPacketSize0
        0x28, 0x0D, // idVendor = 0x0D28
        0x04, 0x02, // idProduct = 0x0204
        bcd[0], bcd[1], // bcdDevice
        1, 2, 3, 1, // iManuf, iProd, iSerial, bNumConfigurations
    ]
}

pub fn device_qualifier_descriptor(pod: &PodSpec) -> Vec<u8> {
    let (cls, sub, proto) = if pod.has_cdc {
        (0xEF, 0x02, 0x01)
    } else {
        (0x00, 0x00, 0x00)
    };
    vec![10, 0x06, 0x10, 0x02, cls, sub, proto, 64, 1, 0]
}

pub fn config_descriptor(pod: &PodSpec) -> Vec<u8> {
    let mut out = Vec::with_capacity(164);
    let num_ifaces = if pod.has_cdc { 5u8 } else { 1u8 };
    out.extend_from_slice(&[9, 0x02, 0, 0, num_ifaces, 1, 0, 0x80, 250]);

    // Interface 0: CMSIS-DAP v2 (WinUSB bulk pair EP1)
    out.extend_from_slice(&[9, 0x04, 0, 0, 2, 0xFF, 0x00, 0x00, 4]);
    out.extend_from_slice(&[7, 0x05, 0x01, 0x02, 0x00, 0x02, 0x00]); // EP1 OUT 512B
    out.extend_from_slice(&[7, 0x05, 0x81, 0x02, 0x00, 0x02, 0x00]); // EP1 IN 512B

    if pod.has_cdc {
        append_cdc_function(&mut out, 1, 0x82, 0x03, 0x83, 5);
        append_cdc_function(&mut out, 3, 0x84, 0x05, 0x85, 6);
    }

    let total = (out.len() as u16).to_le_bytes();
    out[2] = total[0];
    out[3] = total[1];
    out
}

fn append_cdc_function(
    out: &mut Vec<u8>,
    comm_if: u8,
    ep_notify: u8,
    ep_out: u8,
    ep_in: u8,
    str_idx: u8,
) {
    let data_if = comm_if + 1;
    // IAD
    out.extend_from_slice(&[8, 0x0B, comm_if, 2, 0x02, 0x02, 0x01, str_idx]);
    // CDC Comm Interface
    out.extend_from_slice(&[9, 0x04, comm_if, 0, 1, 0x02, 0x02, 0x01, str_idx]);
    out.extend_from_slice(&[5, 0x24, 0x00, 0x10, 0x01]); // Header
    out.extend_from_slice(&[5, 0x24, 0x01, 0x00, data_if]); // Call Mgmt
    out.extend_from_slice(&[4, 0x24, 0x02, 0x02]); // ACM (Line Coding / Serial State)
    out.extend_from_slice(&[5, 0x24, 0x06, comm_if, data_if]); // Union
    out.extend_from_slice(&[7, 0x05, ep_notify, 0x03, 10, 0, 16]); // Notify Int EP
    // CDC Data Interface
    out.extend_from_slice(&[9, 0x04, data_if, 0, 2, 0x0A, 0x00, 0x00, 0]);
    out.extend_from_slice(&[7, 0x05, ep_out, 0x02, 0x00, 0x02, 0x00]); // Bulk OUT 512B
    out.extend_from_slice(&[7, 0x05, ep_in, 0x02, 0x00, 0x02, 0x00]); // Bulk IN 512B
}

pub fn string_descriptor(pod: &PodSpec, index: u8) -> Option<Vec<u8>> {
    if index == 0 {
        return Some(vec![4, 0x03, 0x09, 0x04]);
    }
    if index == 0xEE {
        let mut out = vec![18, 0x03];
        for ch in "MSFT100".encode_utf16() {
            out.extend_from_slice(&ch.to_le_bytes());
        }
        out.push(0x20); // bMS_VendorCode for MS OS 1.0
        out.push(0x00);
        return Some(out);
    }
    let text = match index {
        1 => "Plink",
        2 | 4 => pod.cfg.product,
        3 => pod.cfg.serial,
        5 if pod.has_cdc => "Plink UART 0",
        6 if pod.has_cdc => "Plink UART 1",
        _ => return None,
    };
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let mut out = Vec::with_capacity(2 + utf16.len() * 2);
    out.push((2 + utf16.len() * 2) as u8);
    out.push(0x03);
    for ch in utf16 {
        out.extend_from_slice(&ch.to_le_bytes());
    }
    Some(out)
}

pub fn ms_os_20_descriptor_set(pod: &PodSpec) -> Vec<u8> {
    let mut features = Vec::with_capacity(160);
    // Compatible ID Descriptor (20 bytes): "WINUSB\0\0" + 8 zero subcompat
    features.extend_from_slice(&[
        20, 0, 0x03, 0, b'W', b'I', b'N', b'U', b'S', b'B', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ]);
    // Registry Property Descriptor (DeviceInterfaceGUIDs REG_MULTI_SZ)
    let prop_name: Vec<u16> = "DeviceInterfaceGUIDs\0".encode_utf16().collect();
    let prop_val: Vec<u16> = "{CDB3B5AD-293B-4663-AA36-1AAE46463776}\0\0"
        .encode_utf16()
        .collect();
    let name_bytes = prop_name.len() * 2; // 42
    let val_bytes = prop_val.len() * 2; // 80
    let prop_len = (10 + name_bytes + val_bytes) as u16; // 132
    features.extend_from_slice(&prop_len.to_le_bytes());
    features.extend_from_slice(&0x0004u16.to_le_bytes()); // Registry property
    features.extend_from_slice(&7u16.to_le_bytes()); // REG_MULTI_SZ
    features.extend_from_slice(&(name_bytes as u16).to_le_bytes());
    for u in prop_name {
        features.extend_from_slice(&u.to_le_bytes());
    }
    features.extend_from_slice(&(val_bytes as u16).to_le_bytes());
    for u in prop_val {
        features.extend_from_slice(&u.to_le_bytes());
    }

    let mut set = Vec::with_capacity(180);
    if pod.has_cdc {
        let func_len = (8 + features.len()) as u16;
        let cfg_len = (8 + func_len as usize) as u16;
        let total_len = (10 + cfg_len as usize) as u16;
        set.extend_from_slice(&10u16.to_le_bytes());
        set.extend_from_slice(&0x0000u16.to_le_bytes());
        set.extend_from_slice(&0x0603_0000u32.to_le_bytes());
        set.extend_from_slice(&total_len.to_le_bytes());

        // Configuration subset header (Windows usbhub3 requires 0-based config index!)
        set.extend_from_slice(&8u16.to_le_bytes());
        set.extend_from_slice(&0x0001u16.to_le_bytes());
        set.extend_from_slice(&[0, 0]);
        set.extend_from_slice(&cfg_len.to_le_bytes());

        // Function subset header for bFirstInterface = 0 (CMSIS-DAP)
        set.extend_from_slice(&8u16.to_le_bytes());
        set.extend_from_slice(&0x0002u16.to_le_bytes());
        set.extend_from_slice(&[0, 0]);
        set.extend_from_slice(&func_len.to_le_bytes());
        set.extend_from_slice(&features);
    } else {
        let total_len = (10 + features.len()) as u16;
        set.extend_from_slice(&10u16.to_le_bytes());
        set.extend_from_slice(&0x0000u16.to_le_bytes());
        set.extend_from_slice(&0x0603_0000u32.to_le_bytes());
        set.extend_from_slice(&total_len.to_le_bytes());
        set.extend_from_slice(&features);
    }
    set
}

pub fn bos_descriptor(pod: &PodSpec) -> Vec<u8> {
    let ms_len = (ms_os_20_descriptor_set(pod).len() as u16).to_le_bytes();
    vec![
        // BOS header (5)
        5, 0x0F, 33, 0, 1,
        // MS OS 2.0 Platform Capability Descriptor (28)
        28, 0x10, 0x05, 0x00,
        // UUID D8DD60DF-4589-4CC7-9CD2-659D9E648A9F
        0xDF, 0x60, 0xDD, 0xD8, 0x89, 0x45, 0xC7, 0x4C,
        0x9C, 0xD2, 0x65, 0x9D, 0x9E, 0x64, 0x8A, 0x9F,
        0x00, 0x00, 0x03, 0x06, // Win 8.1+
        ms_len[0], ms_len[1],
        0x21, // bMS_VendorCode
        0x00,
    ]
}

pub fn ms_os_10_compat_id() -> Vec<u8> {
    let mut out = vec![0u8; 40];
    out[0..4].copy_from_slice(&40u32.to_le_bytes());
    out[4..6].copy_from_slice(&0x0100u16.to_le_bytes());
    out[6..8].copy_from_slice(&0x0004u16.to_le_bytes());
    out[8] = 1; // 1 interface section
    out[16] = 0; // Interface 0
    out[17] = 1;
    out[18..24].copy_from_slice(b"WINUSB");
    out
}

pub fn ms_os_10_ext_props() -> Vec<u8> {
    let name: Vec<u16> = "DeviceInterfaceGUIDs\0".encode_utf16().collect();
    let data: Vec<u16> = "{CDB3B5AD-293B-4663-AA36-1AAE46463776}\0\0"
        .encode_utf16()
        .collect();
    let prop_len = (14 + name.len() * 2 + data.len() * 2) as u32;
    let total_len = 10 + prop_len;
    let mut out = Vec::with_capacity(total_len as usize);
    out.extend_from_slice(&total_len.to_le_bytes());
    out.extend_from_slice(&0x0100u16.to_le_bytes());
    out.extend_from_slice(&0x0005u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());

    out.extend_from_slice(&prop_len.to_le_bytes());
    out.extend_from_slice(&7u32.to_le_bytes()); // REG_MULTI_SZ
    out.extend_from_slice(&((name.len() * 2) as u16).to_le_bytes());
    for u in name {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out.extend_from_slice(&((data.len() * 2) as u32).to_le_bytes());
    for u in data {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pod_strings_exclude_v2_and_rename_uarts() {
        let s1 = string_descriptor(&PODS[0], 2).unwrap();
        let s1_txt = String::from_utf16_lossy(
            &s1[2..]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect::<Vec<_>>(),
        );
        assert_eq!(s1_txt, "Plink SWD1 CMSIS-DAP");
        assert!(!s1_txt.contains("v2"));

        let u0 = string_descriptor(&PODS[0], 5).unwrap();
        let u0_txt = String::from_utf16_lossy(
            &u0[2..]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect::<Vec<_>>(),
        );
        assert_eq!(u0_txt, "Plink UART 0");

        let u1 = string_descriptor(&PODS[0], 6).unwrap();
        let u1_txt = String::from_utf16_lossy(
            &u1[2..]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect::<Vec<_>>(),
        );
        assert_eq!(u1_txt, "Plink UART 1");
    }

    #[test]
    fn descriptors_lengths_consistent() {
        let cfg0 = config_descriptor(&PODS[0]);
        assert_eq!(cfg0.len(), 164);
        assert_eq!(u16::from_le_bytes([cfg0[2], cfg0[3]]) as usize, cfg0.len());

        let cfg1 = config_descriptor(&PODS[1]);
        assert_eq!(cfg1.len(), 32);
        assert_eq!(u16::from_le_bytes([cfg1[2], cfg1[3]]) as usize, cfg1.len());

        let ms0 = ms_os_20_descriptor_set(&PODS[0]);
        assert_eq!(u16::from_le_bytes([ms0[8], ms0[9]]) as usize, ms0.len());
        assert_eq!(ms0[14], 0); // 0-based bConfigurationValue for Windows usbhub3
        let ms1 = ms_os_20_descriptor_set(&PODS[1]);
        assert_eq!(u16::from_le_bytes([ms1[8], ms1[9]]) as usize, ms1.len());
    }
}
