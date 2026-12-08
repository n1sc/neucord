package_dir := $(dir $(lastword $(MAKEFILE_LIST)))
native_dir := .ntsc/.neucord-native
websocket_dir := .ntsc/websocket/native

.PHONY: gateway voice

gateway:
	@test -f "$(websocket_dir)/wsio.c" || { echo "Run ntsc pkg install from the app directory first." >&2; exit 1; }
	mkdir -p "$(native_dir)/websocket"
	cp "$(websocket_dir)/wsio.c" "$(websocket_dir)/Makefile" "$(native_dir)/websocket/"
	$(MAKE) -C "$(native_dir)/websocket"

voice: gateway
	cargo build --locked --manifest-path "$(package_dir)native/voice/Cargo.toml" --target-dir "$(native_dir)/voice"
