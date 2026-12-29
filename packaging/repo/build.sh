#!/usr/bin/env bash
# Builds the signed apt and dnf indexes for one release into target/repo, which wrangler deploys.
#
#   packaging/repo/build.sh <tag> <directory with the release's .deb and .rpm>
#
# Needs apt-ftparchive (apt-utils), createrepo_c, and gpg with the secret half of
# public/ferrune.asc in its keyring.
set -euo pipefail

tag="$1"
packages="$(realpath "$2")"
cd "$(dirname "$0")/../.."
out="$PWD/target/repo"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT

key="$(gpg --batch --show-keys --with-colons packaging/repo/public/ferrune.asc | awk -F: '$1 == "fpr" { print $10; exit }')"
sign() { gpg --batch --yes --local-user "$key" "$@"; }

rm -rf "$out"
mkdir -p "$out"
cp -r packaging/repo/public/. "$out"

# pool/<tag>/<file> is what _redirects turns into a GitHub download.
mkdir -p "$stage/deb/pool/$tag" "$stage/rpm/$tag"
cp "$packages"/*.deb "$stage/deb/pool/$tag/"
cp "$packages"/*.rpm "$stage/rpm/$tag/"

dist="$out/deb/dists/stable"
mkdir -p "$dist/main/binary-amd64"
(cd "$stage/deb" && apt-ftparchive packages pool) > "$dist/main/binary-amd64/Packages"
apt-ftparchive \
  -o APT::FTPArchive::Release::Origin=Ferrune \
  -o APT::FTPArchive::Release::Label=Ferrune \
  -o APT::FTPArchive::Release::Suite=stable \
  -o APT::FTPArchive::Release::Codename=stable \
  -o APT::FTPArchive::Release::Components=main \
  -o APT::FTPArchive::Release::Architectures=amd64 \
  release "$dist" > "$stage/Release"
mv "$stage/Release" "$dist/Release"
sign --clearsign --output "$dist/InRelease" "$dist/Release"
sign --armor --detach-sign --output "$dist/Release.gpg" "$dist/Release"

mkdir "$out/rpm"
createrepo_c --quiet --no-database --location-prefix pool --outputdir "$out/rpm" "$stage/rpm"
sign --armor --detach-sign --output "$out/rpm/repodata/repomd.xml.asc" "$out/rpm/repodata/repomd.xml"
