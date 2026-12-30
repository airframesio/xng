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
        let names = std::fs::read_dir("/dev")?.filter_map(|e| e.ok()?.file_name().into_string().ok());
        return Ok(from_ports(names));
    }
    anyhow::ensure!(cfg!(target_os = "linux"), "finding displays works on Linux and macOS only");
    let out = std::process::Command::new("bluetoothctl")
        .arg("devices")
        .output()
        .map_err(|e| anyhow::anyhow!("bluetoothctl (BlueZ) lists the paired devices, and did not run: {e}"))?;
    Ok(from_bluetoothctl(&String::from_utf8_lossy(&out.stdout)))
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
            Some(format!("--display driver={},address={address}   # {name}", model_of(name)?))
        })
        .collect()
}

/// macOS makes `/dev/cu.<name>` for each paired serial device.
fn from_ports(names: impl Iterator<Item = String>) -> Vec<String> {
    let mut found: Vec<_> = names
        .filter_map(|n| Some(format!("--display driver={},port=/dev/{n}", model_of(n.strip_prefix("cu.")?)?)))
        .collect();
    found.sort();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_displays_by_name() {
        let listed = "Device 11:22:33:44:55:66 TimeBox-Evo-audio\nDevice 00:11:22:33:44:55 Keyboard\nNo default controller\n";
        assert_eq!(from_bluetoothctl(listed), ["--display driver=timebox-evo,address=11:22:33:44:55:66   # TimeBox-Evo-audio"]);
        let ports = ["cu.TimeBox-Evo-audio", "tty.TimeBox-Evo-audio", "cu.Bluetooth-Incoming-Port"].map(String::from);
        assert_eq!(from_ports(ports.into_iter()), ["--display driver=timebox-evo,port=/dev/cu.TimeBox-Evo-audio"]);
    }
}
