use crate::gpio::SysfsGpio;
use crate::json::Json;
use crate::swd::{SWD_HW_BASE_POD0, SWD_HW_BASE_POD1, SWD_HW_BASE_POD2};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct PinEntry {
    pub key: String,
    pub header: String,
    pub pin_num: i64,
    pub fpga_pin: String,
    pub sysfs_gpio: u32,
    pub line: i64,
    pub alias: String,
    pub role: String,
    pub pod: Option<String>,
    pub description: String,
    pub direction: String,
    pub active_low: bool,
    pub shared_swd: bool,
    pub current_val: Option<i64>,
}

impl PinEntry {
    pub fn hw_nrst_base(&self) -> Option<u32> {
        match self.key.as_str() {
            "nrst0" | "target_nrst" => Some(SWD_HW_BASE_POD0),
            "nrst1" => Some(SWD_HW_BASE_POD1),
            "nrst2" => Some(SWD_HW_BASE_POD2),
            _ => None,
        }
    }

    pub fn to_json(&self, live_val: Option<i64>, state_override: Option<&str>) -> Json {
        let mut obj = BTreeMap::new();
        obj.insert("header".into(), Json::Str(self.header.clone()));
        obj.insert("pin_num".into(), Json::Int(self.pin_num));
        obj.insert("fpga_pin".into(), Json::Str(self.fpga_pin.clone()));
        obj.insert("sysfs_gpio".into(), Json::Int(self.sysfs_gpio as i64));
        obj.insert("line".into(), Json::Int(self.line));
        obj.insert("alias".into(), Json::Str(self.alias.clone()));
        obj.insert("role".into(), Json::Str(self.role.clone()));
        if let Some(pod) = &self.pod {
            obj.insert("pod".into(), Json::Str(pod.clone()));
        }
        obj.insert("description".into(), Json::Str(self.description.clone()));
        obj.insert("direction".into(), Json::Str(self.direction.clone()));
        obj.insert("active_low".into(), Json::Bool(self.active_low));
        if self.shared_swd {
            obj.insert("shared_swd".into(), Json::Bool(true));
        }
        obj.insert(
            "current_val".into(),
            live_val.map(Json::Int).unwrap_or(Json::Null),
        );
        if let Some(state) = state_override {
            obj.insert("state".into(), Json::Str(state.to_string()));
        }
        Json::Obj(obj)
    }
}

pub const PIN_LABELS_PATH: &str = "/var/lib/plink/pin_labels.json";

#[derive(Debug, Default)]
pub struct PinRegistry {
    pub pins: BTreeMap<String, PinEntry>,
}

impl PinRegistry {
    pub fn load(config_path: &Path, labels_path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(config_path)
            .map_err(|e| format!("Failed reading {}: {}", config_path.display(), e))?;
        let parsed = Json::parse(&raw)?;
        let root_obj = parsed
            .as_obj()
            .ok_or_else(|| "pins.json must be a JSON object".to_string())?;
        let mut pins = BTreeMap::new();
        for (key, val) in root_obj {
            let Some(obj) = val.as_obj() else {
                continue;
            };
            pins.insert(
                key.clone(),
                PinEntry {
                    key: key.clone(),
                    header: obj
                        .get("header")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    pin_num: obj.get("pin_num").and_then(|v| v.as_i64()).unwrap_or(0),
                    fpga_pin: obj
                        .get("fpga_pin")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    sysfs_gpio: obj.get("sysfs_gpio").and_then(|v| v.as_i64()).unwrap_or(0) as u32,
                    line: obj.get("line").and_then(|v| v.as_i64()).unwrap_or(0),
                    alias: obj
                        .get("alias")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    role: obj
                        .get("role")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    pod: obj
                        .get("pod")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                    description: obj
                        .get("description")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    direction: obj
                        .get("direction")
                        .and_then(|v| v.as_str())
                        .unwrap_or("in")
                        .to_string(),
                    active_low: obj
                        .get("active_low")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                    shared_swd: obj
                        .get("shared_swd")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                    current_val: obj.get("current_val").and_then(|v| v.as_i64()),
                },
            );
        }

        if let Ok(labels_raw) = std::fs::read_to_string(labels_path) {
            if let Ok(Json::Obj(labels_map)) = Json::parse(&labels_raw) {
                for (key, item) in labels_map {
                    if let (Some(pin), Some(obj)) = (pins.get_mut(&key), item.as_obj()) {
                        if let Some(a) = obj.get("alias").and_then(|v| v.as_str()) {
                            pin.alias = a.chars().take(64).collect();
                        }
                        if let Some(r) = obj.get("role").and_then(|v| v.as_str()) {
                            pin.role = r.chars().take(64).collect();
                        }
                    }
                }
            }
        }
        Ok(Self { pins })
    }

    pub fn apply_initial_states(&self) {
        for pin in self.pins.values() {
            if pin.shared_swd {
                continue;
            }
            if pin.direction == "out" {
                let _ = SysfsGpio::set_direction(pin.sysfs_gpio, "out");
                let _ = SysfsGpio::write(
                    pin.sysfs_gpio,
                    pin.current_val.unwrap_or(0).clamp(0, 1) as u8,
                );
            } else {
                let _ = SysfsGpio::set_direction(pin.sysfs_gpio, "in");
            }
        }
    }

    pub fn save_labels(&self, labels_path: &Path) -> Result<(), String> {
        let mut root = BTreeMap::new();
        for (key, pin) in &self.pins {
            let mut item = BTreeMap::new();
            item.insert("alias".into(), Json::Str(pin.alias.clone()));
            item.insert("role".into(), Json::Str(pin.role.clone()));
            root.insert(key.clone(), Json::Obj(item));
        }
        let body = Json::Obj(root).to_json_string();
        if let Some(parent) = labels_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = labels_path.with_extension("json.tmp");
        std::fs::write(&tmp, body).map_err(|e| format!("Write labels tmp: {}", e))?;
        std::fs::rename(&tmp, labels_path).map_err(|e| format!("Rename labels: {}", e))?;
        Ok(())
    }

    pub fn resolve_key(&self, query: &str) -> Option<String> {
        if self.pins.contains_key(query) {
            return Some(query.to_string());
        }
        let lower = query.to_ascii_lowercase();
        if matches!(lower.as_str(), "rst" | "nrst") && self.pins.contains_key("nrst0") {
            return Some("nrst0".to_string());
        }
        if matches!(lower.as_str(), "swd" | "clk" | "swclk") && self.pins.contains_key("swclk0") {
            return Some("swclk0".to_string());
        }
        if matches!(lower.as_str(), "dio" | "swdio") && self.pins.contains_key("swdio0") {
            return Some("swdio0".to_string());
        }
        for (k, pin) in &self.pins {
            if pin.alias.eq_ignore_ascii_case(query) || pin.role.eq_ignore_ascii_case(query) {
                return Some(k.clone());
            }
        }
        None
    }
}
