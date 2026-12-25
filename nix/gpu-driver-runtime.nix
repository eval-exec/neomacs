{
  lib,
  pkgs,
}:
let
  mesaVulkanIcdDir = "${pkgs.mesa}/share/vulkan/icd.d";
  mesaEglVendorDir = "${pkgs.mesa}/share/glvnd/egl_vendor.d";
  mesaGbmBackendsDir = "${pkgs.mesa}/lib/gbm";

  # Environment variables that override Linux GPU driver discovery (Vulkan,
  # EGL, GBM). The installed package wrapper (`nix/package.nix`) must never
  # inject any of these: Nixpkgs' loaders already consult `/run/opengl-driver`
  # and standard FHS paths, and wrapper exports leak into Emacs subprocesses.
  forbiddenPackageWrapperEnvVars = [
    "VK_DRIVER_FILES"
    "VK_ICD_FILENAMES"
    "VK_ADD_DRIVER_FILES"
    "__EGL_VENDOR_LIBRARY_DIRS"
    "GBM_BACKENDS_PATH"
  ];
in
{
  inherit
    mesaVulkanIcdDir
    mesaEglVendorDir
    mesaGbmBackendsDir
    forbiddenPackageWrapperEnvVars
    ;

  # Unified Linux Vulkan, EGL, and GBM host-driver discovery for development
  # shells (`nix/dev-shell.nix`, issues #962, #1087, #1413).
  #
  # - Vulkan: Nixpkgs' vulkan-loader is built with
  #   `-DSYSCONFDIR=/run/opengl-driver/share` (`addDriverRunpath.driverLink`),
  #   so NixOS hosts already discover all configured Vulkan ICDs (NVIDIA, AMD,
  #   Intel, lavapipe) without environment overrides. Never export
  #   `VK_DRIVER_FILES` (which disables default discovery and hides proprietary
  #   drivers such as NVIDIA's ICD). On non-NixOS or headless CI hosts where
  #   `<hostOpenGlDriverDir>/share/vulkan/icd.d` is absent, supplement default
  #   discovery with `VK_ADD_DRIVER_FILES` pointing to bundled Mesa ICDs unless
  #   the caller already configured Vulkan discovery.
  # - EGL & GBM: Keep host-first, closure-Mesa-fallback search order identical
  #   between `__EGL_VENDOR_LIBRARY_DIRS` and `GBM_BACKENDS_PATH` so `libEGL`
  #   and `dri_gbm.so` always load from the same Mesa build:
  #   - When the host NixOS generation's glibc matches (or is older than) the
  #     dev shell's glibc, both EGL and GBM load host `/run/opengl-driver`
  #     (including proprietary NVIDIA backends).
  #   - When the host NixOS generation's Mesa requires a newer glibc than the
  #     dev shell's pinned nixpkgs (issue #1413), both libglvnd and Mesa's
  #     `loader_open_driver_lib` fail `dlopen` on `/run/opengl-driver` and fall
  #     through in lockstep to the dev shell's bundled `${pkgs.mesa}`.
  #   - On non-NixOS hosts where `<hostOpenGlDriverDir>/lib/gbm` does not
  #     exist, do NOT export `GBM_BACKENDS_PATH`: it replaces libgbm's default
  #     search path and must not override host FHS paths blindly.
  mkDevShellHook =
    {
      hostOpenGlDriverDir ? "/run/opengl-driver",
    }:
    let
      hostVulkanIcdDir = "${hostOpenGlDriverDir}/share/vulkan/icd.d";
      hostEglVendorDir = "${hostOpenGlDriverDir}/share/glvnd/egl_vendor.d";
      hostGbmBackendsDir = "${hostOpenGlDriverDir}/lib/gbm";
    in
    lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
      if [ ! -d ${lib.escapeShellArg hostVulkanIcdDir} ] \
        && [ -z "''${VK_DRIVER_FILES:-}" ] \
        && [ -z "''${VK_ICD_FILENAMES:-}" ] \
        && [ -z "''${VK_ADD_DRIVER_FILES:-}" ]; then
        _neomacs_vk_icds=()
        for _icd in ${mesaVulkanIcdDir}/*.json; do
          [ -f "$_icd" ] && _neomacs_vk_icds+=("$_icd")
        done
        if [ "''${#_neomacs_vk_icds[@]}" -gt 0 ]; then
          VK_ADD_DRIVER_FILES="$(IFS=:; printf '%s' "''${_neomacs_vk_icds[*]}")"
          export VK_ADD_DRIVER_FILES
        fi
        unset _neomacs_vk_icds _icd
      fi

      if [ -z "''${__EGL_VENDOR_LIBRARY_DIRS:-}" ]; then
        if [ -d ${lib.escapeShellArg hostEglVendorDir} ]; then
          __EGL_VENDOR_LIBRARY_DIRS="${hostEglVendorDir}:${mesaEglVendorDir}"
        else
          __EGL_VENDOR_LIBRARY_DIRS="${mesaEglVendorDir}"
        fi
        export __EGL_VENDOR_LIBRARY_DIRS
      fi

      if [ -d ${lib.escapeShellArg hostGbmBackendsDir} ] \
        && [ -z "''${GBM_BACKENDS_PATH:-}" ]; then
        GBM_BACKENDS_PATH="${hostGbmBackendsDir}:${mesaGbmBackendsDir}"
        export GBM_BACKENDS_PATH
      fi
    '';
}
