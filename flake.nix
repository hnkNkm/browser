{
    inputs = {
        nixpkgs.url = "github:nixos/nixpkgs/nixos-26.05";
        flakelight.url = "github:nix-community/flakelight";
        rust-overlay = {
            url = "github:oxalica/rust-overlay";
            inputs.nixpkgs.follows = "nixpkgs";
        };
    };

    outputs = { flakelight, ... }@inputs: flakelight ./. {
        inherit inputs;
        systems = [ "x86_64-linux" ];
        nixpkgs.overlays = [ inputs.rust-overlay.overlays.default ];
        devShell.packages = pkgs: [
            pkgs.nodejs
            pkgs.rust-bin.stable.latest.default
        ];
    };
}
