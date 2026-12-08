#!/bin/sh
set -e

# Start the atop process accounting daemon
/usr/sbin/atopacctd

# Execute the container's main command
exec "$@"
