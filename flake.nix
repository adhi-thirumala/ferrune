{
  description = "Ferrune development environment";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { nixpkgs, ... }: {
    devShells = nixpkgs.lib.genAttrs [ "x86_64-linux" "aarch64-linux" ] (system:
      let
        pkgs = nixpkgs.legacyPackages.${system};
        inherit (pkgs) lib;
        # LiveKit's bundled libc++ requires Clang 21 or newer.
        mkShell = pkgs.mkShell.override { stdenv = pkgs.clangStdenv; };
        inherit (pkgs.gst_all_1) gstreamer gst-plugins-base;
        plugins = with pkgs.gst_all_1; [
          gstreamer
          gst-plugins-base
          gst-plugins-good
          gst-plugins-bad
          gst-libav
          pkgs.pipewire
        ];
        # Rune and WebRTC open these by soname rather than linking them.
        runtimeLibs = with pkgs; [
          wayland libxkbcommon libxcb libx11
          libxcomposite libxdamage libxext libxfixes libxrandr
          vulkan-loader libglvnd libdrm libgbm libva
          fontconfig icu
          alsa-lib libpulseaudio libopus pipewire
          glib gstreamer gst-plugins-base
        ];
      in {
        default = mkShell {
          packages = with pkgs; [
            rustPlatform.bindgenHook pkg-config cmake
            xdg-utils
          ] ++ lib.optional pkgs.stdenv.hostPlatform.isx86_64 pkgs.nasm;

          buildInputs = with pkgs; [ linuxHeaders glib libx11 libva ];

          NIX_CFLAGS_LINK = "--ld-path=${pkgs.wild}/bin/ld.wild";
          NIX_LDFLAGS = "-rpath ${lib.makeLibraryPath runtimeLibs}";
          GST_PLUGIN_SYSTEM_PATH_1_0 = lib.makeSearchPath "lib/gstreamer-1.0" plugins;
        };
      });
  };
}
