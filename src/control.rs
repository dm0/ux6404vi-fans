use std::time::{Duration, Instant};

pub const MIN_DUTY: i32 = 0;
const LEASE: Duration = Duration::from_secs(8);
const MAX_PWM: u8 = 255;
const COMPANION_MIN_PWM: u8 = 89; // 35% rounded to the nearest PWM step.
pub type Result<T> = std::io::Result<T>;

fn pwm_matches(actual: u8, requested: u8) -> bool {
    if requested == 0 {
        actual == 0
    } else {
        actual.abs_diff(requested) <= 5
            && (requested < COMPANION_MIN_PWM || actual >= COMPANION_MIN_PWM)
    }
}

pub trait Hardware {
    fn manual(&mut self) -> Result<bool>;
    fn set_manual(&mut self, manual: bool) -> Result<()>;
    fn read_pwm(&mut self, channel: usize) -> Result<u8>;
    fn write_pwm(&mut self, channel: usize, value: u8) -> Result<()>;
    fn record_ownership(&mut self, owned: bool) -> Result<()>;
    fn temperatures_ok(&self) -> bool;
}

pub struct Control<H> {
    pub hardware: H,
    requested: [Option<u8>; 2],
    owned: bool,
    last_poll: Instant,
}

impl<H: Hardware> Control<H> {
    pub fn new(hardware: H, owned: bool) -> Self {
        Self {
            hardware,
            requested: [None; 2],
            owned,
            last_poll: Instant::now(),
        }
    }

    pub fn reset_all(&mut self) -> Result<()> {
        self.requested = [None; 2];
        if self.owned {
            for _ in 0..3 {
                let _ = self.hardware.set_manual(false);
                if matches!(self.hardware.manual(), Ok(false)) {
                    self.hardware.record_ownership(false)?;
                    self.owned = false;
                    return Ok(());
                }
            }
            return Err(std::io::Error::other("could not confirm EC automatic mode"));
        }
        Ok(())
    }

    pub fn poll(&mut self) -> Result<[u8; 2]> {
        self.check_health()?;
        let result = self.read_pwms().and_then(|values| {
            if self.owned
                && (!self.hardware.manual()?
                    || values
                        .iter()
                        .zip(self.requested)
                        .any(|(actual, requested)| {
                            !pwm_matches(*actual, requested.unwrap_or(MAX_PWM))
                        }))
            {
                return Err(std::io::Error::other(
                    "EC manual state changed unexpectedly",
                ));
            }
            Ok(values)
        });
        match result {
            Ok(values) => {
                self.last_poll = Instant::now();
                Ok(values)
            }
            Err(error) => self.recover(error),
        }
    }

    fn read_pwms(&mut self) -> Result<[u8; 2]> {
        Ok([self.hardware.read_pwm(0)?, self.hardware.read_pwm(1)?])
    }

    pub fn check_health(&mut self) -> Result<()> {
        if self.owned
            && (self.requested == [None; 2]
                || self.last_poll.elapsed() >= LEASE
                || !self.hardware.temperatures_ok())
        {
            eprintln!("Manual control released after a telemetry timeout or temperature limit");
            self.reset_all()?;
        }
        Ok(())
    }

    pub fn set(&mut self, channel: usize, percent: i32) -> Result<()> {
        if !(MIN_DUTY..=100).contains(&percent) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "duty outside allowed range",
            ));
        }
        let mut next = self.requested;
        next[channel] = Some(((percent * 255 + 50) / 100) as u8);
        if next
            .iter()
            .all(|duty| duty.is_some_and(|pwm| pwm < COMPANION_MIN_PWM))
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "only one fan may run below 35%; calibrate one fan at a time",
            ));
        }
        self.apply(next)
    }

    pub fn reset(&mut self, channel: usize) -> Result<()> {
        let mut next = self.requested;
        next[channel] = None;
        if next == self.requested {
            return Ok(());
        }
        if next == [None; 2] {
            return self.reset_all();
        }
        self.apply(next)
    }

    fn apply(&mut self, next: [Option<u8>; 2]) -> Result<()> {
        if !self.hardware.temperatures_ok() {
            return self.recover(std::io::Error::other(
                "temperature limit or missing thermal sensor",
            ));
        }
        let result = self.write_pair(next);
        match result {
            Ok(()) => {
                self.requested = next;
                Ok(())
            }
            Err(error) => self.recover(error),
        }
    }

    fn write_pair(&mut self, next: [Option<u8>; 2]) -> Result<()> {
        let manual_now = self.hardware.manual()?;
        if !self.owned && manual_now {
            return Err(std::io::Error::other(
                "EC is already in manual mode under another controller",
            ));
        }
        if !self.owned {
            self.hardware.record_ownership(true)?;
            self.owned = true;
            self.last_poll = Instant::now();
        }
        if !manual_now {
            self.hardware.set_manual(true)?;
            if !self.hardware.manual()? {
                return Err(std::io::Error::other("EC did not enter manual mode"));
            }
        }
        // Once the shared manual mode is on, establish the companion's duty
        // before lowering the selected fan, including when that fan stops.
        let order = if next[1].is_none() || next[0].is_some_and(|pwm| pwm < COMPANION_MIN_PWM) {
            [1, 0]
        } else {
            [0, 1]
        };
        for channel in order {
            let pwm = next[channel].unwrap_or(MAX_PWM);
            if !pwm_matches(self.hardware.read_pwm(channel)?, pwm) {
                self.hardware.write_pwm(channel, pwm)?;
                if !pwm_matches(self.hardware.read_pwm(channel)?, pwm) {
                    return Err(std::io::Error::other(
                        "EC PWM readback differs from the request",
                    ));
                }
            }
        }
        Ok(())
    }

    fn recover<T>(&mut self, error: std::io::Error) -> Result<T> {
        match self.reset_all() {
            Ok(()) => Err(error),
            Err(recovery) => Err(std::io::Error::other(format!(
                "{error}; recovery failed: {recovery}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Mock {
        manual: bool,
        owned: bool,
        pwm: [u8; 2],
        fail_pwm: bool,
        fail_auto: bool,
        hot: bool,
    }

    impl Hardware for Mock {
        fn manual(&mut self) -> Result<bool> {
            Ok(self.manual)
        }
        fn set_manual(&mut self, manual: bool) -> Result<()> {
            if self.fail_auto && !manual {
                return Err(std::io::Error::other("mock recovery failure"));
            }
            self.manual = manual;
            Ok(())
        }
        fn read_pwm(&mut self, channel: usize) -> Result<u8> {
            Ok(self.pwm[channel])
        }
        fn write_pwm(&mut self, channel: usize, pwm: u8) -> Result<()> {
            if self.fail_pwm {
                return Err(std::io::Error::other("mock write failure"));
            }
            self.pwm[channel] = pwm;
            Ok(())
        }
        fn record_ownership(&mut self, owned: bool) -> Result<()> {
            self.owned = owned;
            Ok(())
        }
        fn temperatures_ok(&self) -> bool {
            !self.hot
        }
    }

    fn controller() -> Control<Mock> {
        Control::new(
            Mock {
                manual: false,
                owned: false,
                pwm: [70; 2],
                fail_pwm: false,
                fail_auto: false,
                hot: false,
            },
            false,
        )
    }

    #[test]
    fn each_channel_preserves_the_others_setting_and_last_reset_releases() {
        let mut control = controller();
        control.set(0, 50).unwrap();
        assert_eq!(control.hardware.pwm, [128, 255]);
        control.set(1, 70).unwrap();
        assert_eq!(control.hardware.pwm, [128, 179]);
        control.reset(0).unwrap();
        assert_eq!(control.hardware.pwm, [255, 179]);
        control.reset(1).unwrap();
        assert!(!control.hardware.manual);
        assert!(!control.hardware.owned);
    }

    #[test]
    fn rejects_foreign_manual_mode() {
        let mut control = controller();
        control.hardware.manual = true;
        assert!(control.set(1, 50).is_err());
        assert!(control.hardware.manual);
        assert_eq!(control.hardware.pwm, [70; 2]);
    }

    #[test]
    fn allows_zero_on_each_channel_one_at_a_time() {
        let mut control = controller();
        control.hardware.pwm = [3, 3];
        for channel in [0, 1] {
            control.set(channel, 0).unwrap();
            assert_eq!(control.hardware.pwm[channel], 0);
            assert_eq!(control.hardware.pwm[1 - channel], 255);
            assert_eq!(
                control.set(1 - channel, 34).unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
            assert_eq!(control.poll().unwrap()[1 - channel], 255);
            control.set(1 - channel, 35).unwrap();
            assert_eq!(control.hardware.pwm[1 - channel], COMPANION_MIN_PWM);
            control.reset(channel).unwrap();
            control.reset(1 - channel).unwrap();
            assert!(!control.hardware.manual);
        }
    }

    #[test]
    fn write_failure_and_overheating_release_both_fans() {
        let mut control = controller();
        control.hardware.fail_pwm = true;
        assert!(control.set(0, 50).is_err());
        assert!(!control.hardware.manual);
        control.hardware.fail_pwm = false;
        control.set(1, 60).unwrap();
        control.hardware.hot = true;
        control.check_health().unwrap();
        assert!(!control.hardware.manual);
    }

    #[test]
    fn expired_lease_and_failed_recovery_preserve_the_ownership_marker() {
        let mut control = controller();
        control.set(0, 50).unwrap();
        control.last_poll -= LEASE;
        control.hardware.fail_auto = true;
        assert!(control.check_health().is_err());
        assert!(control.hardware.owned);
        control.hardware.fail_auto = false;
        control.check_health().unwrap();
        assert!(!control.hardware.owned);
    }

    #[tokio::test]
    async fn grpc_handlers_publish_and_control_both_channels() {
        use crate::device_service::v1::{device_service_server::DeviceService, *};
        use crate::models::v1::status::Metric;
        use crate::service::Fans;
        use tonic::{Code, Request};

        let fans = Fans::new(controller(), || Ok([2300, 2700]));
        let devices = fans
            .list_devices(Request::new(ListDevicesRequest {}))
            .await
            .unwrap()
            .into_inner()
            .devices;
        let device_id = devices[0].id.clone();
        let channels = &devices[0].info.as_ref().unwrap().channels;
        assert_eq!(channels.len(), 2);
        assert!(channels.contains_key("cpu-fan") && channels.contains_key("gpu-fan"));
        for (channel, duty) in [("cpu-fan", 45), ("gpu-fan", 65)] {
            fans.fixed_duty(Request::new(FixedDutyRequest {
                device_id: device_id.clone(),
                channel_id: channel.into(),
                duty,
            }))
            .await
            .unwrap();
        }
        let rejected = fans
            .fixed_duty(Request::new(FixedDutyRequest {
                device_id: device_id.clone(),
                channel_id: "cpu-fan".into(),
                duty: -1,
            }))
            .await
            .unwrap_err();
        assert_eq!(rejected.code(), Code::InvalidArgument);
        let statuses = fans
            .status(Request::new(StatusRequest {
                device_id: device_id.clone(),
            }))
            .await
            .unwrap()
            .into_inner()
            .status;
        for (status, (expected_rpm, requested_duty)) in
            statuses.iter().zip([(2300, 45.), (2700, 65.)])
        {
            let Some(Metric::Speed(speed)) = &status.metric else {
                panic!("expected fan speed");
            };
            assert_eq!(speed.rpm, Some(expected_rpm));
            assert!((speed.duty.unwrap() - requested_duty).abs() < 0.25);
        }
        for channel in ["cpu-fan", "gpu-fan"] {
            fans.reset_channel(Request::new(ResetChannelRequest {
                device_id: device_id.clone(),
                channel_id: channel.into(),
            }))
            .await
            .unwrap();
        }
    }
}
