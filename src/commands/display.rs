//! `xng display`: list, find and try the displays `--display` can use.

use crate::outputs::display::DisplayTarget;
use xng_display::{Card, Icon, Link, Rgb, MODELS};

#[derive(clap::Subcommand)]
pub enum DisplayCommand {
    /// List the displays xng can drive
    Models,
    /// Look for known displays among this computer's paired Bluetooth devices
    Find,
    /// Put a text on a display, to try it
    Show {
        /// The display, as for --display
        #[arg(long)]
        display: DisplayTarget,
        /// signal, aircraft, vessel, drone, message or alert
        #[arg(long, default_value = "message", value_parser = icon)]
        icon: Icon,
        /// Shown on displays with room for it
        #[arg(long, default_value = "")]
        title: String,
        /// Shown on displays with room for it
        #[arg(long, default_value = "")]
        detail: String,
        /// The text; it scrolls when it is too wide
        text: String,
    },
}

fn icon(name: &str) -> Result<Icon, String> {
    Ok(match name.to_ascii_lowercase().as_str() {
        "signal" => Icon::Signal,
        "aircraft" => Icon::Aircraft,
        "vessel" => Icon::Vessel,
        "drone" => Icon::Drone,
        "message" => Icon::Message,
        "alert" => Icon::Alert,
        _ => return Err("one of signal, aircraft, vessel, drone, message, alert".into()),
    })
}

pub fn run(cmd: DisplayCommand) -> anyhow::Result<()> {
    match cmd {
        DisplayCommand::Models => {
            for m in MODELS {
                let link = match m.link {
                    Link::BluetoothSerial { .. } => "Bluetooth Classic",
                    _ => "other",
                };
                println!("driver={:<14} {} ({}x{}, {link})", m.id, m.name, m.width, m.height);
            }
            println!("driver={:<14} a picture of the screen in this terminal (size=WxH)", "terminal");
        }
        DisplayCommand::Find => {
            let found = find()?;
            for line in &found {
                println!("{line}");
            }
            if found.is_empty() {
                println!("No known display among the paired Bluetooth devices. Pair it in the system's Bluetooth settings first.");
            }
        }
        DisplayCommand::Show { display, icon, title, detail, text } => {
            let color = if icon == Icon::Alert { Rgb::RED } else { Rgb::AMBER };
            display.show_once(&Card { icon, value: text, title, detail, color })?;
        }
    }
    Ok(())
}

/// `--display` values for the paired displays.
fn find() -> anyhow::Result<Vec<String>> {
    if cfg!(target_os = "macos") {
        let out = said("system_profiler", &["-json", "SPBluetoothDataType"])?;
        return Ok(from_system_profiler(&serde_json::from_str(&out)?));
    }
    anyhow::ensure!(cfg!(target_os = "linux"), "finding displays works on Linux and macOS only");
    Ok(from_bluetoothctl(&said("bluetoothctl", &["devices"])?))
}

/// What a command that lists the paired devices prints.
fn said(program: &str, args: &[&str]) -> anyhow::Result<String> {
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .map_err(|e| anyhow::anyhow!("{program} lists the paired devices, and did not run: {e}"))?;
    let text = |bytes| String::from_utf8_lossy(bytes).trim().to_owned();
    // Some reasons, like "No default controller available", are on stdout.
    let why = [text(&out.stderr), text(&out.stdout)].into_iter().find(|t| !t.is_empty());
    anyhow::ensure!(out.status.success(), "{program} could not list the paired devices: {}", why.unwrap_or(out.status.to_string()));
    Ok(text(&out.stdout))
}

fn model_of(name: &str) -> Option<&'static str> {
    let name = name.to_ascii_lowercase();
    MODELS.iter().find(|m| name.starts_with(m.bluetooth_name)).map(|m| m.id)
}

/// Lines like `Device 11:22:33:44:55:66 TimeBox-Evo-audio`.
fn from_bluetoothctl(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| {
            let (address, name) = l.trim().strip_prefix("Device ")?.split_once(' ')?;
            line(address, name)
        })
        .collect()
}

fn line(address: &str, name: &str) -> Option<String> {
    Some(format!("--display driver={},address={address}   # {name}", model_of(name)?))
}

/// The paired devices macOS lists, connected or not:
/// `{"SPBluetoothDataType": [{"device_connected": [{NAME: {"device_address": ...}}]}]}`.
fn from_system_profiler(report: &serde_json::Value) -> Vec<String> {
    let controllers = report["SPBluetoothDataType"].as_array().into_iter().flatten();
    let devices = controllers
        .flat_map(|c| [&c["device_connected"], &c["device_not_connected"]])
        .filter_map(|d| d.as_array())
        .flatten()
        .filter_map(|d| d.as_object())
        .flatten();
    devices.filter_map(|(name, d)| line(d["device_address"].as_str()?, name)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_failed_search_says_why() {
        assert_eq!(said("sh", &["-c", "echo Device"]).unwrap(), "Device");
        for script in ["echo no controller; exit 1", "echo no controller >&2; exit 1"] {
            assert!(said("sh", &["-c", script]).unwrap_err().to_string().ends_with(": no controller"));
        }
        assert!(said("sh", &["-c", "exit 3"]).unwrap_err().to_string().contains('3'));
    }

    #[test]
    fn finds_displays_by_name() {
        let listed = "Device 11:22:33:44:55:66 TimeBox-Evo-audio\nDevice 00:11:22:33:44:55 Keyboard\nNo default controller\n";
        assert_eq!(from_bluetoothctl(listed), ["--display driver=timebox-evo,address=11:22:33:44:55:66   # TimeBox-Evo-audio"]);
        let report = serde_json::json!({"SPBluetoothDataType": [{
            "controller_properties": {"controller_state": "attrib_on"},
            "device_connected": [{"Keyboard": {"device_address": "00:11:22:33:44:55"}}, {"Nameless": {}}],
            "device_not_connected": [{"TimeBox-Evo-audio": {"device_address": "11:22:33:44:55:66"}}],
        }]});
        assert_eq!(from_system_profiler(&report), from_bluetoothctl(listed));
        assert!(from_system_profiler(&serde_json::Value::Null).is_empty());
    }
}
