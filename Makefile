PLUGINDIR = /var/lib/coolercontrol/plugins/ux6404vi-fans
LIBEXECDIR = /usr/local/libexec
UNITDIR = /etc/systemd/system

.PHONY: all check install
all:
	cargo build --locked --release

check:
	cargo fmt --check
	cargo clippy --locked --all-targets -- -D warnings
	cargo test --locked

install:
	install -Dm755 target/release/ux6404vi-fans "$(DESTDIR)$(LIBEXECDIR)/ux6404vi-fans"
	install -Dm644 manifest.toml "$(DESTDIR)$(PLUGINDIR)/manifest.toml"
	install -Dm644 ux6404vi-fans.service "$(DESTDIR)$(UNITDIR)/ux6404vi-fans.service"
