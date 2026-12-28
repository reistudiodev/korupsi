.PHONY: all rust plugins plugin install-plugin run app dmg release test bench makelar clean

all: rust app

rust:
	./scripts/build-rust.sh

# Plugins are separate from the app: each one is its own
# dist/plugins/<name>-<version>.korupsiplugin, installed from Korupsi
# (Settings ▸ Plugins, or double-click the file). Nothing here installs.
PLUGIN_DIRS := plugins/makelar-code plugins/korupsi-bot plugins/image-viewer $(wildcard plugins/languages/*) plugins/neubrutalism-theme examples/korupsi-theme examples/dracula-theme
plugin_dir = $(firstword $(wildcard plugins/$(NAME) examples/$(NAME)))

# Every plugin's package.
plugins:
	@for dir in $(PLUGIN_DIRS); do ./scripts/package-plugin.sh $$dir || exit 1; done

# One plugin's package:  make plugin NAME=makelar-code
plugin:
	@test -n "$(plugin_dir)" || (echo "usage: make plugin NAME=<folder in plugins/ or examples/>" && exit 1)
	./scripts/package-plugin.sh $(plugin_dir)

# Development shortcut, skips the install prompt:  make install-plugin NAME=makelar-code
install-plugin:
	@test -n "$(plugin_dir)" || (echo "usage: make install-plugin NAME=<folder in plugins/ or examples/>" && exit 1)
	./scripts/package-plugin.sh $(plugin_dir) --install

run:
	cargo run -p korupsi-desktop

# The desktop app (Slint): dist/Korupsi Editor.app and its DMG.
app dmg:
	./scripts/build-desktop-dmg.sh

release: dmg

test:
	cargo test --workspace

# Compiles Makelar (Pi, rebranded) into ai-agent/bin/makelar. Needs bun.
makelar:
	./scripts/build-makelar.sh

# Runs Makelar on ai-agent/bench/tasks with real API calls (costs money).
# e.g. make bench ARGS="--label baseline --runs 3"
bench:
	cargo run --release -q -p agent-backends --bin korupsi-bench -- $(ARGS)

clean:
	cargo clean
