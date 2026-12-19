{
  lib,
  pkgs,
}:
let
  mesaVulkanIcdDir = "${pkgs.mesa}/share/vulkan/icd.d";
in
{
  inherit mesaVulkanIcdDir;

  # Nixpkgs' vulkan-loader is built with -DSYSCONFDIR=/run/opengl-driver/share
  # (addDriverRunpath.driverLink), so NixOS hosts already discover all
  # configured Vulkan ICDs (NVIDIA, AMD, Intel, lavapipe) without environment
  # overrides. Never export VK_DRIVER_FILES (which disables default discovery
  # and hides proprietary drivers such as NVIDIA's ICD).
  #
  # In development shells on non-NixOS or headless CI hosts where NixOS's
  # /run/opengl-driver link is absent, supplement default discovery with
  # VK_ADD_DRIVER_FILES pointing to bundled Mesa ICDs unless the caller already
  # configured Vulkan driver discovery.
  mkDevShellHook =
    {
      hostVulkanIcdDir ? "/run/opengl-driver/share/vulkan/icd.d",
    }:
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
    '';
}
