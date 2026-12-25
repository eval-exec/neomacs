{
  lib,
  pkgs,
  package,
  devShell,
}:
let
  gpuDriverRuntime = import ../gpu-driver-runtime.nix {
    inherit lib pkgs;
  };
  forbiddenVarsShell = lib.concatStringsSep " " gpuDriverRuntime.forbiddenPackageWrapperEnvVars;
  forbiddenVarsElisp =
    lib.concatMapStringsSep " " builtins.toJSON
      gpuDriverRuntime.forbiddenPackageWrapperEnvVars;
  unsetForbiddenFlags = lib.concatMapStringsSep " " (
    var: "-u ${var}"
  ) gpuDriverRuntime.forbiddenPackageWrapperEnvVars;
  packagePostInstall = pkgs.writeText "neomacs-package-post-install.sh" (package.postInstall or "");
  devShellHook = pkgs.writeText "neomacs-dev-shell-hook.sh" (devShell.shellHook or "");
in
{
  # Fast, build-free contract check verifying both nix/package.nix and
  # nix/dev-shell.nix honor Linux Vulkan, EGL, and GBM host-driver discovery
  # (issues #962, #1087, #1413).
  check =
    pkgs.runCommand "neomacs-${pkgs.stdenv.hostPlatform.system}-gpu-driver-env-contract"
      {
        nativeBuildInputs = [
          pkgs.bash
          pkgs.coreutils
          pkgs.gnugrep
        ];
      }
      ''
        set -euo pipefail

        # 0. Generated shell fragments must parse cleanly under bash.
        bash -n ${packagePostInstall}
        bash -n ${devShellHook}

        # 1. Production wrapper (nix/package.nix) must never override Vulkan,
        #    EGL, or GBM driver discovery in wrapProgram: Nixpkgs' loaders
        #    already search /run/opengl-driver and standard FHS paths, and
        #    wrapper exports mask host drivers or leak into Emacs subprocesses.
        for forbidden in ${forbiddenVarsShell}; do
          if grep -Fq "$forbidden" ${packagePostInstall}; then
            echo "FAIL: nix/package.nix postInstall must not set $forbidden" >&2
            exit 1
          fi
        done

        # 2. Dev shell (nix/dev-shell.nix) must never export VK_DRIVER_FILES,
        #    which disables default Vulkan loader discovery on NixOS NVIDIA hosts.
        if grep -Eq '^[[:space:]]*export[[:space:]]+VK_DRIVER_FILES=' ${devShellHook}; then
          echo "FAIL: nix/dev-shell.nix must not export VK_DRIVER_FILES" >&2
          exit 1
        fi

        ${lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
          # 3. Verify bundled Mesa actually provides dri_gbm.so and EGL vendor JSONs
          #    so the fallback entries exported by gpu-driver-runtime.nix are real.
          test -f "${gpuDriverRuntime.mesaGbmBackendsDir}/dri_gbm.so"
          egl_jsons=("${gpuDriverRuntime.mesaEglVendorDir}"/*.json)
          test -f "''${egl_jsons[0]}"

          # 4. Verify the generated dev-shell GPU driver snippet across host/caller
          #    combinations: NixOS /run/opengl-driver layout present vs absent,
          #    caller unset vs explicit Vulkan/EGL/GBM overrides.
          host_dir="$(mktemp -d)"
          trap 'rm -rf -- "$host_dir"' EXIT
          mkdir -p \
            "$host_dir/fake-opengl-driver/share/vulkan/icd.d" \
            "$host_dir/fake-opengl-driver/share/glvnd/egl_vendor.d" \
            "$host_dir/fake-opengl-driver/lib/gbm"

          cat > "$host_dir/with-host.sh" <<'EOF'
          ${gpuDriverRuntime.mkDevShellHook { hostOpenGlDriverDir = "__FAKE_HOST__"; }}
          EOF
          sed -i "s|__FAKE_HOST__|$host_dir/fake-opengl-driver|g" "$host_dir/with-host.sh"

          cat > "$host_dir/without-host.sh" <<'EOF'
          ${gpuDriverRuntime.mkDevShellHook {
            hostOpenGlDriverDir = "/nonexistent-neomacs-opengl-driver";
          }}
          EOF

          # Case A: NixOS host driver tree exists, unset caller ->
          #   Vulkan vars stay unset; EGL and GBM both pair host-first + closure Mesa fallback.
          observed="$(env ${unsetForbiddenFlags} \
            bash -euo pipefail -c '
              source "$1"
              printf "drv=%s|icd=%s|add=%s|egl=%s|gbm=%s\n" \
                "''${VK_DRIVER_FILES-<unset>}" \
                "''${VK_ICD_FILENAMES-<unset>}" \
                "''${VK_ADD_DRIVER_FILES-<unset>}" \
                "''${__EGL_VENDOR_LIBRARY_DIRS-<unset>}" \
                "''${GBM_BACKENDS_PATH-<unset>}"
            ' _ "$host_dir/with-host.sh")"
          expected="drv=<unset>|icd=<unset>|add=<unset>|egl=$host_dir/fake-opengl-driver/share/glvnd/egl_vendor.d:${gpuDriverRuntime.mesaEglVendorDir}|gbm=$host_dir/fake-opengl-driver/lib/gbm:${gpuDriverRuntime.mesaGbmBackendsDir}"
          test "$observed" = "$expected"

          # Case B: NixOS host exists, caller sets explicit Vulkan/EGL/GBM overrides -> preserved.
          observed="$(env ${unsetForbiddenFlags} \
            VK_DRIVER_FILES=/run/opengl-driver/share/vulkan/icd.d/nvidia_icd.json \
            __EGL_VENDOR_LIBRARY_DIRS=/custom/egl \
            GBM_BACKENDS_PATH=/custom/gbm \
            bash -euo pipefail -c '
              source "$1"
              printf "drv=%s|add=%s|egl=%s|gbm=%s\n" \
                "''${VK_DRIVER_FILES-<unset>}" \
                "''${VK_ADD_DRIVER_FILES-<unset>}" \
                "''${__EGL_VENDOR_LIBRARY_DIRS-<unset>}" \
                "''${GBM_BACKENDS_PATH-<unset>}"
            ' _ "$host_dir/with-host.sh")"
          test "$observed" = "drv=/run/opengl-driver/share/vulkan/icd.d/nvidia_icd.json|add=<unset>|egl=/custom/egl|gbm=/custom/gbm"

          # Case C: Non-NixOS host dir absent, unset caller ->
          #   VK_ADD_DRIVER_FILES points to existing Mesa JSONs (never VK_DRIVER_FILES),
          #   __EGL_VENDOR_LIBRARY_DIRS points to closure Mesa,
          #   GBM_BACKENDS_PATH stays UNSET (never overrides FHS libgbm default blindly).
          observed="$(env ${unsetForbiddenFlags} \
            bash -euo pipefail -c '
              source "$1"
              test -z "''${VK_DRIVER_FILES+x}"
              test -z "''${VK_ICD_FILENAMES+x}"
              test -z "''${GBM_BACKENDS_PATH+x}"
              test "''${__EGL_VENDOR_LIBRARY_DIRS}" = "${gpuDriverRuntime.mesaEglVendorDir}"
              test -n "''${VK_ADD_DRIVER_FILES:-}"
              IFS=: read -r -a files <<< "$VK_ADD_DRIVER_FILES"
              test "''${#files[@]}" -gt 0
              found_lvp=0
              for f in "''${files[@]}"; do
                test -f "$f"
                case "$f" in
                  */lvp_icd.*.json) found_lvp=1 ;;
                esac
              done
              test "$found_lvp" -eq 1
              echo ok
            ' _ "$host_dir/without-host.sh")"
          test "$observed" = "ok"

          # Case D: Non-NixOS host absent, caller sets VK_DRIVER_FILES & GBM_BACKENDS_PATH -> preserved.
          observed="$(env ${unsetForbiddenFlags} \
            VK_DRIVER_FILES=/custom/nvidia_icd.json \
            GBM_BACKENDS_PATH=/custom/non-nixos-gbm \
            bash -euo pipefail -c '
              source "$1"
              printf "drv=%s|add=%s|gbm=%s\n" \
                "''${VK_DRIVER_FILES-<unset>}" \
                "''${VK_ADD_DRIVER_FILES-<unset>}" \
                "''${GBM_BACKENDS_PATH-<unset>}"
            ' _ "$host_dir/without-host.sh")"
          test "$observed" = "drv=/custom/nvidia_icd.json|add=<unset>|gbm=/custom/non-nixos-gbm"

          # Case E: Non-NixOS host absent, caller sets VK_ICD_FILENAMES -> preserved, no VK_ADD_DRIVER_FILES.
          observed="$(env ${unsetForbiddenFlags} \
            VK_ICD_FILENAMES=/custom/legacy_icd.json \
            bash -euo pipefail -c '
              source "$1"
              printf "icd=%s|add=%s\n" \
                "''${VK_ICD_FILENAMES-<unset>}" \
                "''${VK_ADD_DRIVER_FILES-<unset>}"
            ' _ "$host_dir/without-host.sh")"
          test "$observed" = "icd=/custom/legacy_icd.json|add=<unset>"

          # Case F: Non-NixOS host absent, caller sets VK_ADD_DRIVER_FILES -> preserved.
          observed="$(env ${unsetForbiddenFlags} \
            VK_ADD_DRIVER_FILES=/custom/extra_icd.json \
            bash -euo pipefail -c '
              source "$1"
              printf "drv=%s|add=%s\n" \
                "''${VK_DRIVER_FILES-<unset>}" \
                "''${VK_ADD_DRIVER_FILES-<unset>}"
            ' _ "$host_dir/without-host.sh")"
          test "$observed" = "drv=<unset>|add=/custom/extra_icd.json"
        ''}

        touch "$out"
      '';

  # Runtime check executed inside installed-package-contract against the built
  # $out/bin/neomacs wrapper.
  installedPackageCheck =
    {
      executable,
      env ? "env",
      timeout ? "timeout",
    }:
    ''
      for forbidden in ${forbiddenVarsShell}; do
        if grep -Fq "$forbidden" "${executable}"; then
          echo "FAIL: installed wrapper ${executable} must not set $forbidden" >&2
          exit 1
        fi
      done

      gpu_unset_out="$(${timeout} --signal=TERM --kill-after=5s 30s \
        ${env} ${unsetForbiddenFlags} \
        "${executable}" -Q --batch --eval \
        '(progn
           (dolist (var (quote (${forbiddenVarsElisp})))
             (when (getenv var)
               (error "Wrapper unexpectedly injected %s=%S" var (getenv var))))
           (princ "gpu driver env unset ok\n"))')"
      grep -Fqx 'gpu driver env unset ok' <<<"$gpu_unset_out"

      gpu_caller_out="$(${timeout} --signal=TERM --kill-after=5s 30s \
        ${env} -u VK_ICD_FILENAMES -u VK_ADD_DRIVER_FILES -u __EGL_VENDOR_LIBRARY_DIRS \
        VK_DRIVER_FILES=/run/opengl-driver/share/vulkan/icd.d/nvidia_icd.json \
        GBM_BACKENDS_PATH=/run/opengl-driver/lib/gbm \
        "${executable}" -Q --batch --eval \
        '(progn
           (unless (equal (getenv "VK_DRIVER_FILES")
                          "/run/opengl-driver/share/vulkan/icd.d/nvidia_icd.json")
             (error "Wrapper altered caller VK_DRIVER_FILES: %S" (getenv "VK_DRIVER_FILES")))
           (unless (equal (getenv "GBM_BACKENDS_PATH")
                          "/run/opengl-driver/lib/gbm")
             (error "Wrapper altered caller GBM_BACKENDS_PATH: %S" (getenv "GBM_BACKENDS_PATH")))
           (princ "gpu driver env caller ok\n"))')"
      grep -Fqx 'gpu driver env caller ok' <<<"$gpu_caller_out"
    '';
}
