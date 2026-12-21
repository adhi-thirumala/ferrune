#!/bin/sh
# Starts the local call stack for `cargo test -p ferrune-core --test call -- --ignored`:
# Tuwunel (container `ferrune-hs`, server name `localhost`, port 6167) issuing LiveKit tokens
# natively (MSC4195), and a LiveKit SFU on ws://localhost:7880. Both use host networking so
# the homeserver reaches the SFU at the same URL clients use.
set -eu
here=$(cd "$(dirname "$0")" && pwd)

docker rm -f ferrune-livekit >/dev/null 2>&1 || true
docker run -d --name ferrune-livekit --network host \
    -v "$here/livekit.yaml:/etc/livekit.yaml:ro" \
    livekit/livekit-server:latest --config /etc/livekit.yaml

docker rm -f ferrune-hs >/dev/null 2>&1 || true
docker run -d --name ferrune-hs --network host \
    -v ferrune-hs-db:/var/lib/tuwunel \
    -e TUWUNEL_SERVER_NAME=localhost \
    -e TUWUNEL_DATABASE_PATH=/var/lib/tuwunel \
    -e TUWUNEL_ADDRESS=0.0.0.0 \
    -e TUWUNEL_PORT=6167 \
    -e TUWUNEL_ALLOW_REGISTRATION=true \
    -e TUWUNEL_REGISTRATION_TOKEN=ferrune-dev \
    -e TUWUNEL_ALLOW_FEDERATION=false \
    -e TUWUNEL_LOG=info \
    -e TUWUNEL_LIVEKIT__URL=ws://localhost:7880 \
    -e TUWUNEL_LIVEKIT__API_KEY=ferrune-dev \
    -e TUWUNEL_LIVEKIT__API_SECRET=ferrune-dev-livekit-secret-for-local-tests \
    ghcr.io/matrix-construct/tuwunel:latest

until curl -sf http://localhost:6167/_matrix/client/versions >/dev/null; do sleep 0.5; done
echo "call stack ready: homeserver http://localhost:6167, SFU ws://localhost:7880"
