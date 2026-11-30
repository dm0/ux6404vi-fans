use std::time::{Duration, Instant};

pub const MIN_DUTY: i32 = 0;
const LEASE: Duration = Duration::from_secs(8);
const COMPANION_MIN_PWM: u8 = 26; // 10% rounded to the nearest PWM step.
pub type Result<T> = std::io::Result<T>;

fn pwm_matches(actual: u8, requested: u8) -> bool {
    if requested == 0 {
        actual == 0
    } else {
        actual.abs_diff(requested) <= 5
            && (requested < COMPANION_MIN_PWM || actual >= COMPANION_MIN_PWM)
    }
}

fn matches_target(actual: u8, target: u8, assigned: bool) -> bool {
    if assigned {
        pwm_matches(actual, target)
    } else {
        actual == target
    }
}

fn effective_pwm(requested: [Option<u8>; 2], frozen: [u8; 2]) -> [u8; 2] {
    [
        requested[0].unwrap_or(frozen[0]),
        requested[1].unwrap_or(frozen[1]),
    ]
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
    frozen_pwm: Option<[u8; 2]>,
    owned: bool,
    last_poll: Instant,
}

impl<H: Hardware> Control<H> {
    pub fn new(hardware: H, owned: bool) -> Self {
        Self {
            hardware,
            requested: [None; 2],
            frozen_pwm: None,
            owned,
            last_poll: Instant::now(),
        }
    }

    pub fn reset_all(&mut self) -> Result<()> {
        self.requested = [None; 2];
        self.frozen_pwm = None;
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
            if let Some(frozen) = self.frozen_pwm {
                let targets = effective_pwm(self.requested, frozen);
                if !self.hardware.manual()?
                    || (0..2).any(|channel| {
                        !matches_target(
                            values[channel],
                            targets[channel],
                            self.requested[channel].is_some(),
                        )
                    })
                {
                    return Err(std::io::Error::other(
                        "EC manual state changed unexpectedly",
                    ));
                }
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
        let starting = self.frozen_pwm.is_none();
        let frozen = match self.manual_pwm_snapshot() {
            Ok(frozen) => frozen,
            Err(error) => return self.recover(error),
        };
        let targets = effective_pwm(next, frozen);
        if targets.iter().all(|&pwm| pwm < COMPANION_MIN_PWM) {
            let error = std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "only one fan may run below 10%; first set the other fan to at least 10%",
            );
            return if starting {
                self.recover(error)
            } else {
                Err(error)
            };
        }
        let result = self.write_pair(next, targets);
        match result {
            Ok(()) => {
                self.requested = next;
                Ok(())
            }
            Err(error) => self.recover(error),
        }
    }

    fn manual_pwm_snapshot(&mut self) -> Result<[u8; 2]> {
        let manual_now = self.hardware.manual()?;
        if self.owned {
            return self
                .frozen_pwm
                .filter(|_| manual_now)
                .ok_or_else(|| std::io::Error::other("EC manual session was interrupted"));
        }
        if manual_now {
            return Err(std::io::Error::other(
                "EC is already in manual mode under another controller",
            ));
        }
        self.hardware.record_ownership(true)?;
        self.owned = true;
        self.last_poll = Instant::now();
        self.hardware.set_manual(true)?;
        if !self.hardware.manual()? {
            return Err(std::io::Error::other("EC did not enter manual mode"));
        }
        let frozen = self.read_pwms()?;
        self.frozen_pwm = Some(frozen);
        Ok(frozen)
    }

    fn write_pair(&mut self, next: [Option<u8>; 2], targets: [u8; 2]) -> Result<()> {
        // Confirm the companion duty before lowering a channel below the floor.
        let order = if targets[0] < COMPANION_MIN_PWM {
            [1, 0]
        } else {
            [0, 1]
        };
        for channel in order {
            let pwm = targets[channel];
            let assigned = next[channel].is_some();
            if !matches_target(self.hardware.read_pwm(channel)?, pwm, assigned) {
                self.hardware.write_pwm(channel, pwm)?;
                if !matches_target(self.hardware.read_pwm(channel)?, pwm, assigned) {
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
        assert_eq!(control.hardware.pwm, [128, 70]);
        control.set(1, 70).unwrap();
        assert_eq!(control.hardware.pwm, [128, 179]);
        control.reset(0).unwrap();
        assert_eq!(control.hardware.pwm, [70, 179]);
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
        for channel in [0, 1] {
            let mut control = controller();
            control.set(channel, 0).unwrap();
            assert_eq!(control.hardware.pwm[channel], 0);
            assert_eq!(control.hardware.pwm[1 - channel], 70);
            assert_eq!(
                control.set(1 - channel, 9).unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
            assert_eq!(control.poll().unwrap()[1 - channel], 70);
            control.set(1 - channel, 10).unwrap();
            assert_eq!(control.hardware.pwm[1 - channel], COMPANION_MIN_PWM);
            control.set(channel, 10).unwrap();
            assert_eq!(control.poll().unwrap(), [COMPANION_MIN_PWM; 2]);
            control.reset(channel).unwrap();
            control.reset(1 - channel).unwrap();
            assert!(!control.hardware.manual);
        }
    }

    #[test]
    fn keeps_the_frozen_companion_and_rejects_a_pair_below_the_floor() {
        let mut control = controller();
        control.hardware.pwm = [12, 7];
        assert_eq!(
            control.set(0, 0).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert_eq!(control.hardware.pwm, [12, 7]);
        assert!(!control.hardware.manual);

        control.set(0, 10).unwrap();
        assert_eq!(control.hardware.pwm, [COMPANION_MIN_PWM, 7]);
        control.set(1, 0).unwrap();
        assert_eq!(
            control.reset(0).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert_eq!(control.poll().unwrap(), [COMPANION_MIN_PWM, 0]);
        control.reset(1).unwrap();
        assert_eq!(control.hardware.pwm, [COMPANION_MIN_PWM, 7]);
        control.reset(0).unwrap();
        assert!(!control.hardware.manual);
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
