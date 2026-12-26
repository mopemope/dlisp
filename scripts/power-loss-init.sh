#!/bin/sh
# PID 1 in the disposable test VM. Do not run directly on the host.
[ "$$" = 1 ] || exit 1
export PATH=/bin LD_LIBRARY_PATH=/lib HOME=/tmp XDG_STATE_HOME=/tmp
mount -t devtmpfs devtmpfs /dev
exec >/dev/ttyS0 2>&1 </dev/null
set -eu
mount -t proc proc /proc
mount -t sysfs sys /sys
# shellcheck disable=SC1091
. /modules
wait_device() {
    for _ in 1 2 3 4 5; do
        [ ! -b "$1" ] || return 0
        sleep 1
    done
    return 1
}
wait_device /dev/vda
disk=/dev/vda
case "$PHASE" in
  false-*)
    wait_device /dev/vdb
    # Identify the 1 MiB blank drive independently of probe order.
    if [ "$(cat /sys/class/block/vda/size)" = 2048 ]; then
        other=/dev/vda
        disk=/dev/vdb
    else
        [ "$(cat /sys/class/block/vdb/size)" = 2048 ]
        other=/dev/vdb
    fi
    ;;
esac
mount -t ext4 -o commit=600 "$disk" /disk

# A minimal guest has no udev. Resolve both persistent aliases against real
# virtio block devices, with the registry on the separate initramfs.
use_registry() {
    /bin/busybox mkdir -p /dev/disk/by-id /dev/disk/by-uuid
    /bin/busybox ln -s "$disk" /dev/disk/by-uuid/lab-volume
    /bin/busybox ln -s "$1" /dev/disk/by-id/lab-drive
    export DLISP_TRUSTED_WRITE_REGISTRY=/trusted.json
}

check_pending() {
    set -- /disk/dest/.dlisp-write-*/data-*
    [ "$#" = 1 ]
    cmp /payload "$1"
    cmp /old /disk/dest/target
    set -- "$HOME"/.local/state/dlisp/pending-writes/*
    [ "$#" = 1 ]
    [ -L "$1" ]
}

if [ "$MODE" = jit ]; then
    set -- dlisp --explain-jit /writer.lisp
else
    set -- "/bin/$MODE"
fi

case "$PHASE" in
  verify|cache-verify)
    if [ "$PHASE" = cache-verify ]; then
        cmp /baseline /disk/device-control
    fi
    cmp /payload /disk/dest/target
    [ "$(cat /disk/control)" = old ]
    echo VERIFIED
    ;;
  false-create|false-replace)
    # Reject a manual mismatch, a substituted drive, an ongoing registry
    # update, and a pending retest even with a stale matching approval.
    cmp /baseline /disk/device-control
    check_loss() {
        if [ "$PHASE" = false-create ]; then
            [ ! -e /disk/dest/target ]
        else
            cmp /old /disk/dest/target
        fi
    }
    check_loss
    : > /denied
    export DLISP_TRUSTED_WRITE_DEVICES="$other"
    "$@"
    check_loss
    export DLISP_TRUSTED_WRITE_DEVICES="$disk"
    use_registry "$other"
    "$@"
    check_loss
    rm /dev/disk/by-id/lab-drive
    /bin/busybox ln -s "$disk" /dev/disk/by-id/lab-drive
    # Model the lab agent holding its exclusive directory lock.
    exec 7</
    /bin/flock -xn 7
    "$@"
    check_loss
    /bin/flock -u 7
    exec 7<&-
    export DLISP_TRUSTED_WRITE_REGISTRY=/pending.json
    "$@"
    check_loss
    # An offline controller must not leave an overdue approval usable.
    export DLISP_TRUSTED_WRITE_REGISTRY=/overdue.json
    "$@"
    check_loss
    echo REJECTED
    ;;
  recover)
    HOME=/disk/home XDG_STATE_HOME=/disk/new
    [ "$(cat /disk/control)" = old ]
    check_pending
    # Only the home record is visible. The first startup must retain it
    # while the original destination is hidden by a different filesystem.
    : > /probe
    mount -t tmpfs tmpfs /disk/dest
    "$@"
    umount /disk/dest
    check_pending
    "$@"
    set -- /disk/dest/.dlisp-write-*
    [ ! -e "$1" ]
    set -- "$HOME"/.local/state/dlisp/pending-writes/*
    [ ! -L "$1" ]
    cmp /old /disk/dest/target
    echo RECOVERED
    ;;
  stage)
    HOME=/disk/home XDG_STATE_HOME=/disk/old
    export RUST_LOG=dlisp_core::jit_runner=trace
    strace -f -qq -o /tmp/trace -e trace=renameat -e inject=renameat:delay_enter=300s "$@" &
    tracer=$!
    while :; do
        kill -0 "$tracer"
        set -- /disk/dest/.dlisp-write-*/data-*
        [ ! -f "$1" ] || break
        sleep 1
    done
    # Force a surviving orphan for this test only. The independent
    # acknowledged-write cases below must never get an extra barrier.
    check_pending
    sync
    kill -0 "$tracer"
    if [ "$MODE" = jit ]; then
        # This script defines only main. --explain-jit reports at exit,
        # so verify the trace at dispatch before cutting the VM.
        # Logging is asynchronous. Keep the same deadline as the other
        # guest checks and fail immediately if the traced writer exits.
        while ! /bin/busybox grep -q 'entering compiled JIT function' "$XDG_STATE_HOME/dlisp/debug.log"; do
            kill -0 "$tracer"
            sleep 1
        done
        echo JIT-ENTERED
    fi
    echo STAGED
    ;;
  write|cache-write)
    if [ "$PHASE" = cache-write ]; then
        export DLISP_TRUSTED_WRITE_DEVICES=/dev/vda
        use_registry "$disk"
    fi
    "$@"
    if [ "$PHASE" = cache-write ]; then
        # Bypass the guest page cache without issuing fsync. The host
        # checks these bytes reached the live disk but not the last FLUSH.
        /bin/busybox dd if=/direct of=/disk/device-control bs=4096 count=1 conv=notrunc oflag=direct
        cmp /direct /disk/device-control
    fi
    ;;
  *) exit 1 ;;
esac
if [ "$PHASE" = write ] || [ "$PHASE" = cache-write ] || [ "$PHASE" = stage ]; then
    # Negative control. Leave dirty pages in the guest cache.
    echo unsynced > /disk/control
    [ "$(cat /disk/control)" = unsynced ]
    echo CUT-NOW
fi
exec sleep 300
