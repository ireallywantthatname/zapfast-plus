#!/usr/bin/env bash
set -euo pipefail

assert_checks() {
  local description=$1 expected actual
  expected=$2
  shift 2
  actual=$(printf '%s\0' "$@" | bash .github/scripts/ci-changes.sh | sed -n 's/=true$//p' | paste -sd ' ' -)
  if [[ "$actual" != "$expected" ]]; then
    printf '%s\nExpected:\n%s\nActual:\n%s\n' "$description" "$expected" "$actual" >&2
    return 1
  fi
}

assert_checks 'Docs alone' '' README.md 'docs/guide with spaces.md' packaging/release-notes/v0.27.2.md
assert_checks 'Flatpak has its own workflow' '' packaging/flatpak/rocks.zapfast.ZapFast.yml
assert_checks 'Windows installer alone' 'windows_installer' packaging/windows/zapfast.wxs
assert_checks 'User installer alone' 'user_installer' packaging/install-user.sh
assert_checks 'AUR recipe alone' 'recipes' packaging/arch-plus/zapfast-plus/PKGBUILD
assert_checks 'Native package configuration' 'windows_installer recipes' native-packages.yaml
assert_checks 'Rust source' 'rust' src/app.rs
assert_checks 'Test fixture' 'rust' tests/fixtures/sample.mp4
assert_checks 'Embedded asset' 'rust' assets/wallpaper.svg
assert_checks 'Rust uses the Windows icon' 'rust windows_installer' packaging/windows/zapfast.ico
assert_checks 'Nix files alone' 'nix' flake.lock nix/home-manager.nix
assert_checks 'Shared desktop entry' 'nix user_installer' packaging/applications/zapfast.desktop
assert_checks 'macOS packaging inputs' 'rust nix recipes' packaging/macos/Info.plist
assert_checks 'Changes in separate areas' 'rust nix user_installer' src/app.rs flake.nix packaging/test-install-user.sh
assert_checks 'Cargo manifest' 'audit rust nix' Cargo.toml
assert_checks 'Cargo lockfile' 'audit rust nix' Cargo.lock
assert_checks 'CI rules' 'audit rust nix' .github/workflows/ci.yml
assert_checks 'Packaging workflow' 'windows_installer user_installer recipes' .github/workflows/packaging.yml
assert_checks 'Shared rules' 'audit rust nix windows_installer user_installer recipes' .github/scripts/ci-changes.sh
