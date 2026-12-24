# Agent notes

## GitHub Actions

Test workflow changes locally with [`act`](https://nektosact.com) before pushing:

```sh
# Schema validation only; no Docker daemon needed.
nix shell nixpkgs#act -c act --validate -W .github/workflows/release.yml

# Dry-run a specific event/job. This also needs Docker access.
nix shell nixpkgs#act -c act -n -W .github/workflows/release.yml \
  -P ubuntu-24.04=catthehacker/ubuntu:act-24.04 \
  workflow_dispatch

# Run one Linux job for real (requires Docker; see below).
nix shell nixpkgs#act -c act -W .github/workflows/release.yml \
  -P ubuntu-24.04=catthehacker/ubuntu:act-24.04 \
  -j version workflow_dispatch
```

`act` needs access to the Docker socket (`/var/run/docker.sock`). If `docker ps` fails with
permission denied, run `act` from a shell where the user is in the `docker` group or otherwise has
socket access. The `build` matrix includes macOS and Windows runners that `act` cannot emulate; test
the Linux jobs (`version`, `flatpak`, `arch`, `release`) or validate the full workflow schema.
