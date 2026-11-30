# ASUS UX6404VI fans for CoolerControl

A CoolerControl 5.1 Device Service for the ASUS Zenbook Pro 14 OLED UX6404VI.
It exposes CPU and GPU fans as separate channels with RPM from `asus-wmi` and
PWM from the Healthy Table v17 embedded controller. Apply fixed settings or
CoolerControl Graph, Mix, and Overlay profiles to the channels in the normal
Cooling UI. CoolerControl evaluates the curves and sends individual duty values.

## Control behavior

- Each channel accepts 0–100% raw duty. A request is rejected if it would leave
  both fans below 10% at the same time. On the development laptop, the fans
  started spinning around 5% and ran steadily at 10% during calibration.
- The EC has one global manual mode. A channel without an active setting keeps
  the PWM captured when manual mode began. If you reset one channel while the
  other remains assigned, the reset channel returns to its captured PWM,
  provided the resulting pair meets the 10% rule. Resetting the final active
  channel gives the EC automatic control of both fans.
- Missing thermal telemetry, CPU package or ACPI temperature at or above 85 °C,
  stale status polls, and EC write/readback failures trigger automatic recovery.
  The service checks recovery by reading the EC mode back. After recovery,
  explicitly reapply the desired settings in CoolerControl if necessary.
- The systemd watchdog restarts a stalled service. The service records ownership
  before switching to manual. An independent stop command and subsequent service
  startup retry recovery if the previous process left the ownership marker.
  Recovery still depends on a responsive EC and a functioning host. This service
  does not extend the EC's hardware protection.
- Use one EC writer. Stop this service before using EC diagnostics, another
  Healthy Table tool, or another tool configured to manually control these fans.
- The controller and protocol were bench-checked separately on UX6404VI. Validate
  the installed service and sleep/resume behavior before relying on unattended
  manual control. Reset both channels to Default before suspending until verified.

## Calibration

At idle, set both fans under **ASUS Zenbook Fans** to a fixed speed, for
example 50% raw duty for the first calibration. Confirm both fans are spinning
at a stable speed. Keep both fixed settings active so the companion fan has
a known duty throughout the sweep. A companion left at **Default** would
instead hold its captured duty, which might be below the minimum needed for
the sweep to reach zero.

Open **Cooling → Calibration**, select both channels, and set **Fans at a
time** to **1**. The sweep overrides one channel at a time, leaving the other
at its fixed setting. CoolerControl restores the swept channel's saved fixed
setting at the end of its sweep, before starting the next. The resting fan's
raw duty must be at least 10% so the sweep can reach 0% on the other channel.

After both sweeps complete, restore the desired fan settings or select
**Default** on both channels to hand control back to firmware. Review existing
profiles because CoolerControl remaps their duty scale after calibration.

## Build and install

The service requires Linux x86-64, systemd, and CoolerControl 5.1.2. Building
from source requires Rust with Cargo, a C compiler, Make, and `protoc`.
The checks use Rust 1.98.1 with rustfmt and Clippy.

```sh
git clone https://github.com/dm0/ux6404vi-fans.git
cd ux6404vi-fans
make
make check
```

For optional staging without writing to the system, use `make install
DESTDIR=/path/to/staging`. To install on the supported laptop, run:

```sh
sudo make install
sudo systemctl daemon-reload
sudo systemctl enable ux6404vi-fans.service
sudo systemctl restart coolercontrold.service
```

When upgrading an already installed service, rebuild, run `sudo make install`
and `sudo systemctl daemon-reload`, then run
`sudo systemctl restart ux6404vi-fans.service coolercontrold.service`.

The Debian/Ubuntu CoolerControl service runs as root and connects to a root-only
Unix socket. A CoolerControl installation running as a different user cannot
access this socket. The plugin appears under **Plugins** and as **ASUS Zenbook
Fans** in **Devices**. The original ASUS hwmon device is still available for
monitoring. Confirm RPM telemetry before applying any profile, and verify
firmware automatic mode by setting both fan channels to Default.

To stop manual control and disable the service:

```sh
sudo systemctl disable --now ux6404vi-fans.service
```

Inspect recovery or startup failures with
`journalctl -u ux6404vi-fans.service -b`. An EC port access failure can occur if
the running kernel denies raw I/O. The service has no fallback to unverified
registers or firmware interfaces on other models.

## License and third-party sources

This project is licensed under [GNU GPL version 3 or later](LICENSE).

The gRPC protocol definitions are from the
[CoolerControl 5.1.2 release](https://gitlab.com/coolercontrol/coolercontrol/-/tree/5.1.2/coolercontrold/daemon/resources/proto),
copyright Guy Boldon, Eren Simsek, and contributors. The files retain their
upstream copyright and GPL-3.0-or-later notices.
The low-level EC transport in `native/` is from
[Keyitdev/asus-fan-control-ec](https://github.com/Keyitdev/asus-fan-control-ec/tree/71fa54b5c3856797bcde4cbdebbed9a49454a42e),
copyright 2026 Keyitdev, and is distributed under GPL-3.0-or-later.
