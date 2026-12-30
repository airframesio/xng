//! Bluetooth Classic on macOS, through Apple's IOBluetooth.
//!
//! IOBluetooth wants the program's main thread and an event loop there, and
//! macOS ends a program that may not use Bluetooth. So xng starts itself a
//! second time as a small relay between the display and the socket that is the
//! relay's standard input and output.
//!
//! The serial port macOS makes for a paired display is no way around this: on
//! a real Timebox-Evo it went silent after its first use while still taking
//! every byte.

use super::unix::{Fd, READY};
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol};
use objc2::{define_class, msg_send, AnyThread, DefinedClass};
use objc2_core_foundation::{kCFRunLoopDefaultMode, CFRunLoop};
use objc2_foundation::NSString;
use objc2_io_bluetooth::{IOBluetoothDevice, IOBluetoothRFCOMMChannel, IOBluetoothRFCOMMChannelDelegate};
use std::cell::Cell;
use std::ffi::c_void;
use std::io::{Read, Write};
use std::sync::mpsc::{sync_channel, TryRecvError};

const ARGUMENT: &str = "--display-relay";

/// Connect, through a relay.
pub fn connect(address: [u8; 6], channel: u8) -> anyhow::Result<Fd> {
    let mut relay = std::process::Command::new(std::env::current_exe()?);
    relay.arg(ARGUMENT).arg(address.map(|b| format!("{b:02x}")).join("-")).arg(channel.to_string());
    Fd::through(relay)
}

/// Be the relay, when this process was started as one.
pub fn relay_if_asked() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [flag, address, channel] = &args[..] else { return };
    if flag != ARGUMENT {
        return;
    }
    let result = channel.parse().map_err(|_| "bad channel".to_string()).and_then(|c| relay(address, c));
    if let Err(e) = &result {
        let _ = std::io::stdout().write_all(e.as_bytes());
        let _ = std::io::stdout().flush();
    }
    std::process::exit(result.is_err() as i32);
}

define_class!(
    // SAFETY: NSObject has no rules for subclasses, and this one has no Drop.
    #[unsafe(super(NSObject))]
    #[name = "XngDisplayRelay"]
    #[ivars = Cell<bool>]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl IOBluetoothRFCOMMChannelDelegate for Delegate {
        #[unsafe(method(rfcommChannelData:data:length:))]
        fn data(&self, _: Option<&IOBluetoothRFCOMMChannel>, data: *mut c_void, length: usize) {
            if data.is_null() {
                return;
            }
            // SAFETY: IOBluetooth passes `length` bytes, valid during the call.
            let bytes = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), length) };
            let mut out = std::io::stdout();
            let _ = out.write_all(bytes).and_then(|()| out.flush());
        }

        #[unsafe(method(rfcommChannelClosed:))]
        fn closed(&self, _: Option<&IOBluetoothRFCOMMChannel>) {
            self.ivars().set(true);
        }
    }
);

fn relay(address: &str, channel: u8) -> Result<(), String> {
    let delegate = Delegate::alloc().set_ivars(Cell::new(false));
    // SAFETY: the plain initialiser of NSObject.
    let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
    let mut open = None;
    // SAFETY: this is the main thread, and `delegate` outlives the channel.
    let status = unsafe {
        let device = IOBluetoothDevice::deviceWithAddressString(Some(&NSString::from_str(address)))
            .ok_or_else(|| format!("{address} is not a Bluetooth address"))?;
        device.openRFCOMMChannelSync_withChannelID_delegate(Some(&mut open), channel, Some(&delegate))
    };
    let Some(link) = open.filter(|_| status == 0) else {
        return Err(format!(
            "no connection on channel {channel} (error {status:#010x}): is it on, paired with this Mac, and not in use by a phone?"
        ));
    };
    let mut out = std::io::stdout();
    out.write_all(&[READY]).and_then(|()| out.flush()).map_err(|e| e.to_string())?;

    let (tx, rx) = sync_channel::<Vec<u8>>(4);
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n @ 1..) = std::io::stdin().read(&mut buf) {
            if tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    // SAFETY: as above.
    let mtu = unsafe { link.getMTU() }.max(1) as usize;
    while !delegate.ivars().get() {
        // SAFETY: a constant of the system.
        CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, 0.01, true);
        match rx.try_recv() {
            Ok(mut bytes) => {
                for part in bytes.chunks_mut(mtu) {
                    // SAFETY: the pointer and length of `part`, which the call
                    // only reads.
                    let status = unsafe { link.writeSync_length(part.as_mut_ptr().cast(), part.len() as u16) };
                    if status != 0 {
                        return Ok(()); // The closed socket tells xng.
                    }
                }
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => break,
        }
    }
    // SAFETY: as above.
    unsafe { link.closeChannel() };
    Ok(())
}
