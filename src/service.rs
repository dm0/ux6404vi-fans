use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tonic::{Request, Response, Status};

use crate::control::{Control, Hardware, MIN_DUTY};
use crate::device_service::v1::device_service_server::DeviceService;
use crate::device_service::v1::*;
use crate::models::v1::{self as models, ChannelInfo, Device, DeviceInfo, SpeedOptions};

const DEVICE: &str = "ux6404vi";
const CHANNELS: [(&str, &str); 2] = [("cpu-fan", "CPU Fan"), ("gpu-fan", "GPU Fan")];
type Rpc<T> = Result<Response<T>, Status>;

pub struct Fans<H> {
    control: Arc<Mutex<Control<H>>>,
    fan_rpms: fn() -> std::io::Result<[u32; 2]>,
    started: Instant,
}

impl<H> Clone for Fans<H> {
    fn clone(&self) -> Self {
        Self {
            control: Arc::clone(&self.control),
            fan_rpms: self.fan_rpms,
            started: self.started,
        }
    }
}

fn device_id(id: &str) -> Result<(), Status> {
    if id == DEVICE {
        Ok(())
    } else {
        Err(Status::not_found("unknown device"))
    }
}

fn channel_id(device: &str, channel: &str) -> Result<usize, Status> {
    device_id(device)?;
    CHANNELS
        .iter()
        .position(|(id, _)| *id == channel)
        .ok_or_else(|| Status::not_found("unknown fan channel"))
}

fn unavailable(error: std::io::Error) -> Status {
    if error.kind() == std::io::ErrorKind::WouldBlock {
        Status::failed_precondition(error.to_string())
    } else {
        Status::unavailable(error.to_string())
    }
}

impl<H: Hardware> Fans<H> {
    pub fn new(control: Control<H>, fan_rpms: fn() -> std::io::Result<[u32; 2]>) -> Self {
        Self {
            control: Arc::new(Mutex::new(control)),
            fan_rpms,
            started: Instant::now(),
        }
    }

    pub fn release(&self) -> std::io::Result<()> {
        self.control.lock().unwrap().reset_all()
    }

    pub fn check_health(&self) {
        if let Err(error) = self.control.lock().unwrap().check_health() {
            eprintln!("EC recovery needs attention: {error}");
        }
    }
}

#[tonic::async_trait]
impl<H: Hardware + Send + 'static> DeviceService for Fans<H> {
    async fn health(&self, _: Request<HealthRequest>) -> Rpc<HealthResponse> {
        Ok(Response::new(HealthResponse {
            name: "ASUS UX6404VI Fans".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            status: health_response::Status::Ok.into(),
            uptime_seconds: self.started.elapsed().as_secs(),
        }))
    }

    async fn list_devices(&self, _: Request<ListDevicesRequest>) -> Rpc<ListDevicesResponse> {
        let channels = CHANNELS
            .into_iter()
            .map(|(id, label)| {
                (
                    id.into(),
                    ChannelInfo {
                        label: Some(label.into()),
                        options: Some(models::channel_info::Options::SpeedOptions(SpeedOptions {
                            min_duty: MIN_DUTY as u32,
                            max_duty: 100,
                            fixed_enabled: true,
                            extension: None,
                        })),
                    },
                )
            })
            .collect::<HashMap<_, _>>();
        Ok(Response::new(ListDevicesResponse {
            devices: vec![Device {
                id: DEVICE.into(),
                name: "ASUS Zenbook Fans".into(),
                info: Some(DeviceInfo {
                    channels,
                    model: Some("ASUS Zenbook Pro 14 OLED UX6404VI".into()),
                    ..Default::default()
                }),
                ..Default::default()
            }],
        }))
    }

    async fn initialize_device(
        &self,
        request: Request<InitializeDeviceRequest>,
    ) -> Rpc<InitializeDeviceResponse> {
        device_id(&request.get_ref().device_id)?;
        self.release().map_err(unavailable)?;
        Ok(Response::new(InitializeDeviceResponse {}))
    }

    async fn shutdown(&self, _: Request<ShutdownRequest>) -> Rpc<ShutdownResponse> {
        self.release().map_err(unavailable)?;
        Ok(Response::new(ShutdownResponse {}))
    }

    async fn status(&self, request: Request<StatusRequest>) -> Rpc<StatusResponse> {
        device_id(&request.get_ref().device_id)?;
        let rpm = match (self.fan_rpms)() {
            Ok(rpm) => rpm,
            Err(error) => {
                self.release().map_err(unavailable)?;
                return Err(unavailable(error));
            }
        };
        let pwm = self.control.lock().unwrap().poll().map_err(unavailable)?;
        let status = CHANNELS
            .iter()
            .enumerate()
            .map(|(channel, (id, _))| models::Status {
                id: (*id).into(),
                metric: Some(models::status::Metric::Speed(models::status::FanSpeed {
                    duty: Some(f64::from(pwm[channel]) * 100. / 255.),
                    rpm: Some(rpm[channel]),
                })),
            })
            .collect();
        Ok(Response::new(StatusResponse { status }))
    }

    async fn reset_channel(
        &self,
        request: Request<ResetChannelRequest>,
    ) -> Rpc<ResetChannelResponse> {
        let request = request.into_inner();
        let channel = channel_id(&request.device_id, &request.channel_id)?;
        self.control
            .lock()
            .unwrap()
            .reset(channel)
            .map_err(unavailable)?;
        Ok(Response::new(ResetChannelResponse {}))
    }

    async fn enable_manual_fan_control(
        &self,
        request: Request<EnableManualFanControlRequest>,
    ) -> Rpc<EnableManualFanControlResponse> {
        let request = request.into_inner();
        channel_id(&request.device_id, &request.channel_id)?;
        // Do not freeze the EC until a concrete duty is supplied by FixedDuty.
        Ok(Response::new(EnableManualFanControlResponse {}))
    }

    async fn fixed_duty(&self, request: Request<FixedDutyRequest>) -> Rpc<FixedDutyResponse> {
        let request = request.into_inner();
        let channel = channel_id(&request.device_id, &request.channel_id)?;
        if !(MIN_DUTY..=100).contains(&request.duty) {
            return Err(Status::invalid_argument(format!(
                "duty must be {MIN_DUTY}–100%"
            )));
        }
        self.control
            .lock()
            .unwrap()
            .set(channel, request.duty)
            .map_err(unavailable)?;
        Ok(Response::new(FixedDutyResponse {}))
    }

    async fn speed_profile(&self, _: Request<SpeedProfileRequest>) -> Rpc<SpeedProfileResponse> {
        Err(Status::unimplemented(
            "profiles are evaluated by CoolerControl",
        ))
    }

    async fn lighting(&self, _: Request<LightingRequest>) -> Rpc<LightingResponse> {
        Err(Status::unimplemented("no lighting channels"))
    }

    async fn lcd(&self, _: Request<LcdRequest>) -> Rpc<LcdResponse> {
        Err(Status::unimplemented("no LCD channels"))
    }

    async fn custom_function_one(
        &self,
        _: Request<CustomFunctionOneRequest>,
    ) -> Rpc<CustomFunctionOneResponse> {
        Err(Status::unimplemented("no custom function"))
    }
}
