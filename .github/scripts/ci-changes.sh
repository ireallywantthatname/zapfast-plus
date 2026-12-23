#!/usr/bin/env bash
set -eu

# Read NUL-delimited paths from git diff and write GitHub Actions outputs.
audit=false
rust=false
nix=false
windows_installer=false
user_installer=false
recipes=false

while IFS= read -r -d '' path; do
  case "$path" in
    Cargo.toml|Cargo.lock|.cargo/*|rust-toolchain|rust-toolchain.toml|.github/workflows/ci.yml|.github/scripts/ci-changes.sh|.github/scripts/test-ci-changes.sh)
      audit=true
      rust=true
      nix=true
      ;;
    src/*|tests/*|examples/*|assets/*|contrib/omarchy/*|packaging/windows/zapfast.ico|packaging/windows/zapfast.iss)
      rust=true
      ;;
    build.rs|packaging/icons/*|packaging/macos/*)
      rust=true
      nix=true
      ;;
    flake.nix|flake.lock|nix/*|packaging/applications/*)
      nix=true
      ;;
  esac

  case "$path" in
    *.md)
      ;;
    .github/workflows/packaging.yml|.github/workflows/release.yml|.github/scripts/ci-changes.sh|.github/scripts/test-ci-changes.sh)
      windows_installer=true
      user_installer=true
      recipes=true
      ;;
    native-packages.yaml)
      windows_installer=true
      recipes=true
      ;;
    packaging/windows/*|packaging/winget/*|packaging/zapfast-portable.txt)
      windows_installer=true
      ;;
    packaging/install-user.sh|packaging/test-install-user.sh|packaging/applications/*.desktop|packaging/icons/zapfast.svg)
      user_installer=true
      ;;
    packaging/arch/*|packaging/arch-plus/*|packaging/homebrew/*|packaging/rpm/*|packaging/macos/*|contrib/omarchy/*|packaging/test-install.sh|packaging/check-runtime-libs.c)
      recipes=true
      ;;
  esac
done

printf 'audit=%s\nrust=%s\nnix=%s\n' "$audit" "$rust" "$nix"
printf 'windows_installer=%s\nuser_installer=%s\nrecipes=%s\n' "$windows_installer" "$user_installer" "$recipes"
