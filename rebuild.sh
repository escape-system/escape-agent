#!/usr/bin/env bash
set -euo pipefail
DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
echo "==> Building Web UI..."
cd "$DIR/ui" && ./build.sh
echo "==> Building Rust release binary..."
cd "$DIR" && cargo build --release -p escape-cli --bin escape-agent
echo "==> Installing binary to /usr/local/bin/escape-agent..."
install -m 0755 "$DIR/target/release/escape-agent" /usr/local/bin/escape-agent.new
mv -f /usr/local/bin/escape-agent.new /usr/local/bin/escape-agent
echo "==> Restarting escape-agent.service..."
systemctl restart escape-agent.service
echo "==> Status:"
systemctl status escape-agent.service --no-pager
