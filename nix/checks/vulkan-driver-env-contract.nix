{
  lib,
  pkgs,
  package,
  devShell,
}:
let
  vulkanRuntime = import ../vulkan-runtime.nix {
    inherit lib pkgs;
  };
  packagePostInstall = pkgs.writeText "neomacs-package-post-install.sh" (package.postInstall or "");
  devShellHook = pkgs.writeText "neomacs-dev-shell-hook.sh" (devShell.shellHook or "");
in
{
  # Fast, build-free contract check verifying both nix/package.nix and
  # nix/dev-shell.nix honor NixOS/Khronos Vulkan ICD discovery (GH #1087).
  check =
    pkgs.runCommand "neomacs-${pkgs.stdenv.hostPlatform.system}-vulkan-driver-env-contract"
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

        # 1. Production wrapper (nix/package.nix) must never override Vulkan or
        #    EGL driver discovery in wrapProgram: Nixpkgs' vulkan-loader and
        #    libglvnd already search /run/opengl-driver and standard FHS paths,
        #    and setting VK_DRIVER_FILES / VK_ADD_DRIVER_FILES masks host drivers
        #    or duplicates GPUs and leaks into Emacs subprocesses.
        for forbidden in VK_DRIVER_FILES VK_ICD_FILENAMES VK_ADD_DRIVER_FILES __EGL_VENDOR_LIBRARY_DIRS; do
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
          # 3. Verify the generated dev-shell Vulkan snippet across host/caller
          #    combinations: NixOS host link present vs absent, caller unset vs
          #    explicit VK_DRIVER_FILES / VK_ICD_FILENAMES / VK_ADD_DRIVER_FILES.
          host_dir="$(mktemp -d)"
          trap 'rm -rf -- "$host_dir"' EXIT

          cat > "$host_dir/with-host.sh" <<'EOF'
          ${vulkanRuntime.mkDevShellHook { hostVulkanIcdDir = "/etc"; }}
          EOF
          cat > "$host_dir/without-host.sh" <<'EOF'
          ${vulkanRuntime.mkDevShellHook {
            hostVulkanIcdDir = "/nonexistent-neomacs-opengl-driver/share/vulkan/icd.d";
          }}
          EOF

          # Case A: host /run/opengl-driver/share/vulkan/icd.d exists, unset caller.
          observed="$(env -u VK_DRIVER_FILES -u VK_ICD_FILENAMES -u VK_ADD_DRIVER_FILES \
            bash -euo pipefail -c '
              source "$1"
              printf "drv=%s|icd=%s|add=%s\n" \
                "''${VK_DRIVER_FILES-<unset>}" \
                "''${VK_ICD_FILENAMES-<unset>}" \
                "''${VK_ADD_DRIVER_FILES-<unset>}"
            ' _ "$host_dir/with-host.sh")"
          test "$observed" = "drv=<unset>|icd=<unset>|add=<unset>"

          # Case B: host dir exists, caller sets VK_DRIVER_FILES -> preserved.
          observed="$(env -u VK_ICD_FILENAMES -u VK_ADD_DRIVER_FILES \
            VK_DRIVER_FILES=/run/opengl-driver/share/vulkan/icd.d/nvidia_icd.json \
            bash -euo pipefail -c '
              source "$1"
              printf "drv=%s|add=%s\n" \
                "''${VK_DRIVER_FILES-<unset>}" \
                "''${VK_ADD_DRIVER_FILES-<unset>}"
            ' _ "$host_dir/with-host.sh")"
          test "$observed" = "drv=/run/opengl-driver/share/vulkan/icd.d/nvidia_icd.json|add=<unset>"

          # Case C: host dir absent (e.g. Ubuntu CI), unset caller -> sets
          #         VK_ADD_DRIVER_FILES (never VK_DRIVER_FILES) to existing Mesa JSONs.
          observed="$(env -u VK_DRIVER_FILES -u VK_ICD_FILENAMES -u VK_ADD_DRIVER_FILES \
            bash -euo pipefail -c '
              source "$1"
              test -z "''${VK_DRIVER_FILES+x}"
              test -z "''${VK_ICD_FILENAMES+x}"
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

          # Case D: host dir absent, caller sets VK_DRIVER_FILES -> preserved, no VK_ADD_DRIVER_FILES.
          observed="$(env -u VK_ICD_FILENAMES -u VK_ADD_DRIVER_FILES \
            VK_DRIVER_FILES=/custom/nvidia_icd.json \
            bash -euo pipefail -c '
              source "$1"
              printf "drv=%s|add=%s\n" \
                "''${VK_DRIVER_FILES-<unset>}" \
                "''${VK_ADD_DRIVER_FILES-<unset>}"
            ' _ "$host_dir/without-host.sh")"
          test "$observed" = "drv=/custom/nvidia_icd.json|add=<unset>"

          # Case E: host dir absent, caller sets VK_ICD_FILENAMES -> preserved, no VK_ADD_DRIVER_FILES.
          observed="$(env -u VK_DRIVER_FILES -u VK_ADD_DRIVER_FILES \
            VK_ICD_FILENAMES=/custom/legacy_icd.json \
            bash -euo pipefail -c '
              source "$1"
              printf "icd=%s|add=%s\n" \
                "''${VK_ICD_FILENAMES-<unset>}" \
                "''${VK_ADD_DRIVER_FILES-<unset>}"
            ' _ "$host_dir/without-host.sh")"
          test "$observed" = "icd=/custom/legacy_icd.json|add=<unset>"

          # Case F: host dir absent, caller sets VK_ADD_DRIVER_FILES -> preserved.
          observed="$(env -u VK_DRIVER_FILES -u VK_ICD_FILENAMES \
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
      for forbidden in VK_DRIVER_FILES VK_ICD_FILENAMES VK_ADD_DRIVER_FILES __EGL_VENDOR_LIBRARY_DIRS; do
        if grep -Fq "$forbidden" "${executable}"; then
          echo "FAIL: installed wrapper ${executable} must not set $forbidden" >&2
          exit 1
        fi
      done

      vk_unset_out="$(${timeout} --signal=TERM --kill-after=5s 30s \
        ${env} -u VK_DRIVER_FILES -u VK_ICD_FILENAMES -u VK_ADD_DRIVER_FILES -u __EGL_VENDOR_LIBRARY_DIRS \
        "${executable}" -Q --batch --eval \
        '(progn
           (dolist (var (quote ("VK_DRIVER_FILES" "VK_ICD_FILENAMES" "VK_ADD_DRIVER_FILES" "__EGL_VENDOR_LIBRARY_DIRS")))
             (when (getenv var)
               (error "Wrapper unexpectedly injected %s=%S" var (getenv var))))
           (princ "vulkan env unset ok\n"))')"
      grep -Fqx 'vulkan env unset ok' <<<"$vk_unset_out"

      vk_caller_out="$(${timeout} --signal=TERM --kill-after=5s 30s \
        ${env} -u VK_ICD_FILENAMES -u VK_ADD_DRIVER_FILES \
        VK_DRIVER_FILES=/run/opengl-driver/share/vulkan/icd.d/nvidia_icd.json \
        "${executable}" -Q --batch --eval \
        '(progn
           (unless (equal (getenv "VK_DRIVER_FILES")
                          "/run/opengl-driver/share/vulkan/icd.d/nvidia_icd.json")
             (error "Wrapper altered caller VK_DRIVER_FILES: %S" (getenv "VK_DRIVER_FILES")))
           (princ "vulkan env caller ok\n"))')"
      grep -Fqx 'vulkan env caller ok' <<<"$vk_caller_out"
    '';
}
