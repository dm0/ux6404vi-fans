use std::fs;
use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};

use crate::control::Hardware;

pub const RUNTIME: &str = "/run/ux6404vi-fans";
pub const SOCKET: &str = "/run/ux6404vi-fans/device.sock";
const MARKER: &str = "/run/ux6404vi-fans/manual";

unsafe extern "C" {
    fn ux_open() -> i32;
    fn ux_version() -> i32;
    fn ux_count() -> i32;
    fn ux_mode() -> i32;
    fn ux_set_mode(manual: u8) -> i32;
    fn ux_duty(channel: i32) -> i32;
    fn ux_set_duty(channel: i32, duty: u8) -> i32;
}

pub struct Ec;

impl Ec {
    pub fn open() -> Result<Self> {
        if fs::read_to_string("/sys/class/dmi/id/board_name")?.trim() != "UX6404VI"
            || fs::read_to_string("/sys/class/dmi/id/board_vendor")?.trim()
                != "ASUSTeK COMPUTER INC."
        {
            return Err(Error::other("expected an ASUS UX6404VI"));
        }
        // All calls run on the current-thread Tokio runtime. Linux I/O port
        // permissions are granted to this OS thread by the transport.
        if unsafe { ux_open() != 0 || ux_version() != 17 || ux_count() != 2 } {
            return Err(Error::other("expected Healthy Table v17 and two fans"));
        }
        Ok(Self)
    }

    pub fn recovery_pending() -> Result<bool> {
        Path::new(MARKER).try_exists()
    }
}

fn outcome(code: i32, operation: &str) -> Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(Error::other(operation.to_owned()))
    }
}

fn hwmon(name: &str) -> Option<PathBuf> {
    fs::read_dir("/sys/class/hwmon")
        .ok()?
        .flatten()
        .find_map(|entry| {
            let path = entry.path();
            (fs::read_to_string(path.join("name")).ok()?.trim() == name).then_some(path)
        })
}

fn read_number(path: &Path) -> Result<u32> {
    fs::read_to_string(path)?
        .trim()
        .parse()
        .map_err(Error::other)
}

pub fn fan_rpms() -> Result<[u32; 2]> {
    let path = hwmon("asus").ok_or_else(|| Error::other("asus-wmi hwmon is unavailable"))?;
    Ok([
        read_number(&path.join("fan1_input"))?,
        read_number(&path.join("fan2_input"))?,
    ])
}

impl Hardware for Ec {
    fn manual(&mut self) -> Result<bool> {
        match unsafe { ux_mode() } {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Error::other("invalid or unreadable EC mode")),
        }
    }

    fn set_manual(&mut self, manual: bool) -> Result<()> {
        outcome(
            unsafe { ux_set_mode(u8::from(manual)) },
            "EC mode write failed",
        )
    }

    fn read_pwm(&mut self, channel: usize) -> Result<u8> {
        u8::try_from(unsafe { ux_duty(channel as i32) })
            .map_err(|_| Error::other("EC PWM read failed"))
    }

    fn write_pwm(&mut self, channel: usize, pwm: u8) -> Result<()> {
        outcome(
            unsafe { ux_set_duty(channel as i32, pwm) },
            "EC PWM write failed",
        )
    }

    fn record_ownership(&mut self, owned: bool) -> Result<()> {
        if owned {
            return fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(MARKER)
                .map(|_| ());
        }
        match fs::remove_file(MARKER) {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    fn temperatures_ok(&self) -> bool {
        [("coretemp", 85_000), ("acpitz", 85_000)]
            .into_iter()
            .all(|(name, max)| {
                hwmon(name)
                    .and_then(|path| read_number(&path.join("temp1_input")).ok())
                    .is_some_and(|temp| temp > 0 && temp < max)
            })
    }
}
