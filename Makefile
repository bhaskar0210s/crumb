APP       := Crumb
VERSION   := 3.0.1
BUILD     := build
BUNDLE    := $(BUILD)/$(APP).app
CONTENTS  := $(BUNDLE)/Contents
BINARY    := $(CONTENTS)/MacOS/$(APP)
DMG       := $(BUILD)/$(APP).dmg
ICON      := resources/$(APP).icns
PREFIX    ?= /Applications

# The GitHub repository that updates come from ("owner/name"), taken from the clone's origin.
REPOSITORY ?= $(shell git remote get-url origin 2>/dev/null | sed -E 's,^(git@github\.com:|https://github\.com/),,; s,\.git$$,,')

MIN_MACOS := 26.0
export MACOSX_DEPLOYMENT_TARGET := $(MIN_MACOS)

# Code signing identity: "-" (ad hoc) for local builds. Releases are signed with the project's own certificate
# (SHA-1 below), so every version has the same designated requirement: macOS keeps Crumb's permissions across
# updates, and Homebrew sees the same signer when it upgrades the cask.
RELEASE_ID    := 81F65FC5A119EA54887FA776BB93DAB3F18BAE31
SIGN_ID       ?= -
SIGN_KEYCHAIN ?=
SIGN          := codesign --force --sign "$(SIGN_ID)" $(if $(SIGN_KEYCHAIN),--keychain "$(SIGN_KEYCHAIN)") --timestamp=none

# Cargo works out what changed; its output is copied into the bundle only when it relinks.
CARGO_APP := target/release/crumb-app
BUNDLED   := $(BINARY) $(CONTENTS)/Info.plist $(CONTENTS)/Resources/$(APP).icns

# Waits for a running copy to quit first: `open` fails while it is still exiting.
STOP      := pkill -x $(APP) && while pgrep -x $(APP) >/dev/null; do sleep 0.1; done; true

.PHONY: all app dmg release run test dev leakcheck install uninstall icon clean FORCE

all: app

app: $(BUILD)/.signed

$(CARGO_APP): FORCE
	@cargo build --release --locked --bin crumb-app

# Sign whenever something in the bundle changed.
$(BUILD)/.signed: $(BUNDLED)
	@$(SIGN) $(BUNDLE)
	@touch $@
	@echo "Built $(BUNDLE) ($$(du -sh $(BUNDLE) | cut -f1))"

$(BINARY): $(CARGO_APP)
	@mkdir -p $(@D)
	@cp $< $@

$(CONTENTS)/Info.plist: resources/Info.plist Makefile
	@mkdir -p $(@D)
	@sed -e 's/__VERSION__/$(VERSION)/g' -e 's#__REPOSITORY__#$(REPOSITORY)#g' $< > $@

$(CONTENTS)/Resources/$(APP).icns: $(ICON)
	@mkdir -p $(@D)
	@cp $< $@

# A disk image to drag Crumb into Applications from.
dmg: app
	@rm -rf $(BUILD)/dmg $(DMG)
	@mkdir -p $(BUILD)/dmg
	@ditto $(BUNDLE) $(BUILD)/dmg/$(APP).app
	@ln -s /Applications $(BUILD)/dmg/Applications
	@hdiutil create -quiet -volname $(APP) -srcfolder $(BUILD)/dmg -fs HFS+ -format ULMO -ov $(DMG)
	@rm -rf $(BUILD)/dmg
	@echo "Built $(DMG) ($$(du -sh $(DMG) | cut -f1))"

# Certificate-signed app and disk image for GitHub releases (see .github/workflows/release.yml).
release:
	@rm -rf $(BUILD)
	@$(MAKE) dmg SIGN_ID="$(RELEASE_ID)" SIGN_KEYCHAIN="$(SIGN_KEYCHAIN)" VERSION="$(VERSION)" REPOSITORY="$(REPOSITORY)"
	@codesign --verify --deep --strict $(BUNDLE)
	@codesign -d -r- $(BUNDLE) 2>&1 | grep -q 'certificate leaf' || (echo "release is not certificate-signed" && false)
	@test "$$(lipo -archs $(BINARY))" = arm64 || (echo "release is not arm64 only" && false)
	@vtool -show-build $(BINARY) | grep -q "minos $(MIN_MACOS)" || (echo "release has the wrong minimum macOS" && false)

# Unit tests for the core: history storage, fuzzy search, text handling and version checks.
test:
	@cargo test --locked

# Dev build with test hooks (see src/app/dev.rs): --demo-history, --render, --soak and --roundtrip, plus
# CRUMB_TEST_* settings for a running copy. It has its own bundle id, so it never touches the real Crumb's settings
# or login item, uses a private pasteboard and refuses to run without CRUMB_DATA. It is built apart in target/dev,
# so it never replaces the release build.
DEV := $(BUILD)/dev/$(APP).app
dev: resources/Info.plist dev.entitlements $(ICON)
	@CARGO_PROFILE_RELEASE_STRIP=none cargo build --release --locked --features dev --target-dir target/dev --bin crumb-app
	@mkdir -p $(DEV)/Contents/MacOS $(DEV)/Contents/Resources
	@cp $(ICON) $(DEV)/Contents/Resources/$(APP).icns
	@cp target/dev/release/crumb-app $(DEV)/Contents/MacOS/$(APP)
	@sed -e 's/__VERSION__/$(VERSION)/g' -e 's#__REPOSITORY__#$(REPOSITORY)#g' -e 's/app\.crumb\.Crumb/app.crumb.Crumb.dev/' \
		resources/Info.plist > $(DEV)/Contents/Info.plist
	@codesign --force --sign - --entitlements dev.entitlements $(DEV)
	@echo "Built $(DEV)"

# Leak check: a demo history through 40 rounds of opening the list offscreen, with previews, searches and settings.
leakcheck: dev
	@rm -rf $(BUILD)/leakcheck
	@$(DEV)/Contents/MacOS/$(APP) --demo-history $(BUILD)/leakcheck > /dev/null
	CRUMB_DATA=$(BUILD)/leakcheck MallocStackLogging=1 leaks --atExit -- $(DEV)/Contents/MacOS/$(APP) --soak 40

run: app
	@$(STOP)
	@open $(BUNDLE)

install: app
	@$(STOP)
	@rm -rf "$(PREFIX)/$(APP).app"
	@ditto $(BUNDLE) "$(PREFIX)/$(APP).app"
	@open "$(PREFIX)/$(APP).app"
	@echo "Installed $(PREFIX)/$(APP).app"

uninstall:
	@$(STOP)
	@rm -rf "$(PREFIX)/$(APP).app"

# Redraws the app icon (resources/Crumb.icns) with tools/icon.rs.
icon: tools/icon.rs
	@rm -rf $(BUILD)/icon.iconset
	@mkdir -p $(BUILD)/icon.iconset
	@cargo run --release --locked --example icon -- $(BUILD)/icon.iconset
	@iconutil -c icns $(BUILD)/icon.iconset -o $(ICON)
	@echo "Wrote $(ICON)"

clean:
	rm -rf $(BUILD) target
