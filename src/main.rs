use std::collections::HashMap;
use std::mem::size_of;

use anyhow::{anyhow, Result};
use serde::Serialize;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{LUID, WIN32_ERROR};
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_MODE_INFO_TYPE_TARGET,
    DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_RATIONAL, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
    DISPLAYCONFIG_SOURCE_MODE, DISPLAYCONFIG_TARGET_DEVICE_NAME, DISPLAYCONFIG_TARGET_MODE,
    DISPLAYCONFIG_VIDEO_SIGNAL_INFO, QDC_ONLY_ACTIVE_PATHS, QDC_VIRTUAL_MODE_AWARE,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayDevicesW, DISPLAYCONFIG_PATH_ACTIVE, DISPLAY_DEVICEW, DISPLAY_DEVICE_PRIMARY_DEVICE,
};

fn main() -> Result<()> {
    let report = gather_display_report()?;
    let json = serde_json::to_string_pretty(&report)?;
    println!("{}", json);
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct AdapterId {
    high_part: i32,
    low_part: u32,
}

impl AdapterId {
    fn to_hex(self) -> String {
        format!("{:08X}{:08X}", self.high_part as u32, self.low_part)
    }
}

impl From<LUID> for AdapterId {
    fn from(value: LUID) -> Self {
        Self {
            high_part: value.HighPart,
            low_part: value.LowPart,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct SourceKey {
    adapter: AdapterId,
    source_id: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct TargetKey {
    adapter: AdapterId,
    target_id: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum OverallTopology {
    Single,
    Extend,
    Mirror,
    Hybrid,
}

#[derive(Serialize)]
struct DisplayReport {
    topology: OverallTopology,
    summary: Summary,
    logical_displays: Vec<LogicalDisplay>,
    physical_displays: Vec<PhysicalDisplay>,
}

#[derive(Serialize)]
struct Summary {
    num_logical_displays: usize,
    num_physical_displays: usize,
    source_ids: Vec<u32>,
    using_only_one_display: bool,
}

#[derive(Serialize)]
struct LogicalDisplay {
    id: String,
    adapter_luid: String,
    source_id: u32,
    device_name: Option<String>,
    position: Option<Position>,
    resolution: Option<Resolution>,
    pixel_format: Option<String>,
    attached_physical_displays: Vec<String>,
    is_primary: bool,
    is_cloned: bool,
}

#[derive(Serialize)]
struct PhysicalDisplay {
    id: String,
    adapter_luid: String,
    target_id: u32,
    friendly_name: Option<String>,
    device_path: Option<String>,
    output_technology: Option<String>,
    is_active_path: bool,
    is_connected: bool,
    is_mirrored: bool,
    driving_logical_display: String,
    signal_mode: Option<SignalMode>,
}

#[derive(Serialize)]
struct Position {
    x: i32,
    y: i32,
}

#[derive(Serialize)]
struct Resolution {
    width: u32,
    height: u32,
}

#[derive(Serialize)]
struct SignalMode {
    width: u32,
    height: u32,
    refresh_hz: Option<f32>,
}

fn gather_display_report() -> Result<DisplayReport> {
    let flags = QDC_ONLY_ACTIVE_PATHS | QDC_VIRTUAL_MODE_AWARE;
    let mut path_count = 0u32;
    let mut mode_count = 0u32;

    unsafe {
        let status = GetDisplayConfigBufferSizes(flags, &mut path_count, &mut mode_count);
        if status != WIN32_ERROR(0) {
            return Err(anyhow!("GetDisplayConfigBufferSizes failed: {:?}", status));
        }
    }

    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];

    unsafe {
        let status = QueryDisplayConfig(
            flags,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        );
        if status != WIN32_ERROR(0) {
            return Err(anyhow!("QueryDisplayConfig failed: {:?}", status));
        }
    }

    paths.truncate(path_count as usize);
    modes.truncate(mode_count as usize);

    let mut source_modes: HashMap<SourceKey, DISPLAYCONFIG_SOURCE_MODE> = HashMap::new();
    let mut target_modes: HashMap<TargetKey, DISPLAYCONFIG_TARGET_MODE> = HashMap::new();

    for mode in &modes {
        let adapter = AdapterId::from(mode.adapterId);
        if mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
            let key = SourceKey {
                adapter,
                source_id: mode.id,
            };
            let source_mode = unsafe { mode.Anonymous.sourceMode };
            source_modes.insert(key, source_mode);
        } else if mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_TARGET {
            let key = TargetKey {
                adapter,
                target_id: mode.id,
            };
            let target_mode = unsafe { mode.Anonymous.targetMode };
            target_modes.insert(key, target_mode);
        }
    }

    let mut logical_map: HashMap<SourceKey, usize> = HashMap::new();
    let mut physical_map: HashMap<TargetKey, usize> = HashMap::new();
    let mut logicals: Vec<LogicalDisplay> = Vec::new();
    let mut physicals: Vec<PhysicalDisplay> = Vec::new();

    for path in &paths {
        let source_key = SourceKey {
            adapter: AdapterId::from(path.sourceInfo.adapterId),
            source_id: path.sourceInfo.id,
        };

        let logical_idx = if let Some(&idx) = logical_map.get(&source_key) {
            idx
        } else {
            let logical = build_logical_display(path, &source_modes)?;
            logicals.push(logical);
            let idx = logicals.len() - 1;
            logical_map.insert(source_key, idx);
            idx
        };

        let target_key = TargetKey {
            adapter: AdapterId::from(path.targetInfo.adapterId),
            target_id: path.targetInfo.id,
        };

        let physical_idx = if let Some(&idx) = physical_map.get(&target_key) {
            idx
        } else {
            let physical = build_physical_display(path, &target_modes, logical_idx, &logicals)?;
            physicals.push(physical);
            let idx = physicals.len() - 1;
            physical_map.insert(target_key, idx);
            idx
        };

        let physical_id = physicals[physical_idx].id.clone();
        if !logicals[logical_idx]
            .attached_physical_displays
            .iter()
            .any(|id| id == &physical_id)
        {
            logicals[logical_idx].attached_physical_displays.push(physical_id);
        }

        if path.flags & DISPLAYCONFIG_PATH_ACTIVE != 0 {
            physicals[physical_idx].is_active_path = true;
        }

        if path.targetInfo.targetAvailable.into() {
            physicals[physical_idx].is_connected = true;
        }
    }

    for logical in &mut logicals {
        logical.is_cloned = logical.attached_physical_displays.len() > 1;
    }

    for physical in &mut physicals {
        let logical_id = logicals
            .iter()
            .find(|l| l.id == physical.driving_logical_display)
            .map(|l| l.is_cloned)
            .unwrap_or(false);
        physical.is_mirrored = logical_id;
    }

    let topology = classify_topology(&logicals);

    let summary = Summary {
        num_logical_displays: logicals.len(),
        num_physical_displays: physicals.len(),
        source_ids: logicals.iter().map(|l| l.source_id).collect(),
        using_only_one_display: matches!(topology, OverallTopology::Single),
    };

    Ok(DisplayReport {
        topology,
        summary,
        logical_displays: logicals,
        physical_displays: physicals,
    })
}

fn build_logical_display(
    path: &DISPLAYCONFIG_PATH_INFO,
    source_modes: &HashMap<SourceKey, DISPLAYCONFIG_SOURCE_MODE>,
) -> Result<LogicalDisplay> {
    let source_key = SourceKey {
        adapter: AdapterId::from(path.sourceInfo.adapterId),
        source_id: path.sourceInfo.id,
    };

    let adapter_hex = source_key.adapter.to_hex();
    let id = format!("{}:{}", adapter_hex, source_key.source_id);

    let device_name = get_source_device_name(path.sourceInfo.adapterId, path.sourceInfo.id).ok();
    let mode = source_modes.get(&source_key);

    let (position, resolution, pixel_format) = if let Some(mode) = mode {
        (
            Some(Position {
                x: mode.position.x,
                y: mode.position.y,
            }),
            Some(Resolution {
                width: mode.width,
                height: mode.height,
            }),
            Some(format!("{:?}", mode.pixelFormat)),
        )
    } else {
        (None, None, None)
    };

    let is_primary = device_name
        .as_deref()
        .map(|name| is_primary_device(name))
        .unwrap_or(false);

    Ok(LogicalDisplay {
        id,
        adapter_luid: adapter_hex,
        source_id: source_key.source_id,
        device_name,
        position,
        resolution,
        pixel_format,
        attached_physical_displays: Vec::new(),
        is_primary,
        is_cloned: false,
    })
}

fn build_physical_display(
    path: &DISPLAYCONFIG_PATH_INFO,
    target_modes: &HashMap<TargetKey, DISPLAYCONFIG_TARGET_MODE>,
    logical_idx: usize,
    logicals: &[LogicalDisplay],
) -> Result<PhysicalDisplay> {
    let target_key = TargetKey {
        adapter: AdapterId::from(path.targetInfo.adapterId),
        target_id: path.targetInfo.id,
    };

    let adapter_hex = target_key.adapter.to_hex();
    let id = format!("{}:{}", adapter_hex, target_key.target_id);

    let target_device = get_target_device_name(path.targetInfo.adapterId, path.targetInfo.id).ok();
    let (friendly_name, device_path) = target_device
        .map(|info| (info.friendly_name, info.device_path))
        .unwrap_or((None, None));

    let output_technology = Some(format!("{:?}", path.targetInfo.outputTechnology));

    let signal_mode = target_modes
        .get(&target_key)
        .and_then(|mode| mode_to_signal(mode));

    let driving_logical_display = logicals
        .get(logical_idx)
        .map(|l| l.id.clone())
        .unwrap_or_else(|| "unknown".to_string());

    Ok(PhysicalDisplay {
        id,
        adapter_luid: adapter_hex,
        target_id: target_key.target_id,
        friendly_name,
        device_path,
        output_technology,
        is_active_path: path.flags & DISPLAYCONFIG_PATH_ACTIVE != 0,
        is_connected: path.targetInfo.targetAvailable.into(),
        is_mirrored: false,
        driving_logical_display,
        signal_mode,
    })
}

fn rational_to_hz(rational: DISPLAYCONFIG_RATIONAL) -> Option<f32> {
    if rational.Denominator == 0 {
        None
    } else {
        Some(rational.Numerator as f32 / rational.Denominator as f32)
    }
}

fn mode_to_signal(mode: &DISPLAYCONFIG_TARGET_MODE) -> Option<SignalMode> {
    let info: DISPLAYCONFIG_VIDEO_SIGNAL_INFO = mode.targetVideoSignalInfo;
    let width = info.activeSize.cx;
    let height = info.activeSize.cy;
    let refresh = rational_to_hz(info.vSyncFreq);
    Some(SignalMode {
        width,
        height,
        refresh_hz: refresh,
    })
}

fn classify_topology(logicals: &[LogicalDisplay]) -> OverallTopology {
    if logicals.len() <= 1 {
        if logicals.first().map(|l| l.is_cloned).unwrap_or(false) {
            OverallTopology::Mirror
        } else {
            OverallTopology::Single
        }
    } else {
        let total = logicals.len();
        let clones = logicals.iter().filter(|l| l.is_cloned).count();
        if clones == 0 {
            OverallTopology::Extend
        } else if clones == total {
            OverallTopology::Mirror
        } else {
            OverallTopology::Hybrid
        }
    }
}

fn get_source_device_name(adapter: LUID, source_id: u32) -> Result<String> {
    let mut name = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
    name.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
    name.header.adapterId = adapter;
    name.header.id = source_id;
    name.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;

    let status = unsafe { DisplayConfigGetDeviceInfo(&mut name.header as *mut _) };
    if status != 0 {
        return Err(anyhow!("DisplayConfigGetDeviceInfo(GET_SOURCE_NAME) failed: {status}"));
    }

    wide_array_to_string(&name.viewGdiDeviceName)
        .ok_or_else(|| anyhow!("Empty source device name"))
}

struct TargetNameInfo {
    friendly_name: Option<String>,
    device_path: Option<String>,
}

fn get_target_device_name(adapter: LUID, target_id: u32) -> Result<TargetNameInfo> {
    let mut name = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
    name.header.size = size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
    name.header.adapterId = adapter;
    name.header.id = target_id;
    name.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;

    let status = unsafe { DisplayConfigGetDeviceInfo(&mut name.header as *mut _) };
    if status != 0 {
        return Err(anyhow!("DisplayConfigGetDeviceInfo(GET_TARGET_NAME) failed: {status}"));
    }

    Ok(TargetNameInfo {
        friendly_name: wide_array_to_string(&name.monitorFriendlyDeviceName),
        device_path: wide_array_to_string(&name.monitorDevicePath),
    })
}

fn wide_array_to_string(buf: &[u16]) -> Option<String> {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    if len == 0 {
        None
    } else {
        String::from_utf16(&buf[..len]).ok()
    }
}

fn is_primary_device(device_name: &str) -> bool {
    let mut adapter_index = 0u32;

    loop {
        let mut adapter = DISPLAY_DEVICEW::default();
        adapter.cb = size_of::<DISPLAY_DEVICEW>() as u32;

        let success = unsafe { EnumDisplayDevicesW(PCWSTR::null(), adapter_index, &mut adapter, 0).as_bool() };
        if !success {
            break;
        }

        let name = wide_array_to_string(&adapter.DeviceName);
        if name.as_deref() == Some(device_name) {
            return adapter.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE != 0;
        }

        adapter_index += 1;
    }

    false
}

