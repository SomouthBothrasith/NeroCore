#!/bin/sh
# Run from the repository root on x86_64 Linux. No host system changes.
set -eu
# Only simple case names may become guest arguments or log/disk names.
for option in ${SWAPS:-no yes}; do
    case "$option" in yes|no) ;; *) exit 2 ;; esac
done
for option in ${JOBS:-spike leak multi outside chain}; do
    case "$option" in spike|leak|multi|outside|chain) ;; *) exit 2 ;; esac
done
modes=${MODES:-"none guard"}
for option in $modes; do
    case "$option" in none|guard) ;; *) exit 2 ;; esac
done
case ${SWAP_PERCENT:-10} in 10|25) ;; *) exit 2 ;; esac
here=$(pwd)
: "${QEMU:=qemu-system-x86_64}" "${BUSYBOX:=$(command -v busybox)}"
: "${KERNEL:=/usr/lib/modules/$(uname -r)/vmlinuz}"
test -r "$KERNEL"
test -w /dev/kvm
test "$(id -u)" -ne 0
mkdir -p target
work=$(mktemp -d "$here/target/guard-vm.XXXXXX")
echo "Guest logs in $work"
root=$work/root
mkdir -p "$root/bin" "$root/dev" "$root/proc" "$root/sys" "$root/usr/lib" "$root/etc"
ln -s usr/lib "$root/lib"
ln -s usr/lib "$root/lib64"
install -m755 tests/guard-vm/init "$root/init"
install -m755 "$BUSYBOX" "$root/bin/busybox"
cp target/release/nerocore target/release/nerocore-daemon "$root/bin/"
rustc --edition 2024 -O -C strip=symbols tests/guard-vm/bench.rs -o "$root/bin/bench"
for f in "$root/bin/"*; do
    ldd "$f" 2>/dev/null | awk '/=> \//{print $3} /^[[:space:]]*\//{print $1}' | while read -r lib; do
        cp -L "$lib" "$root/usr/lib/"
    done
done
cp -L /lib64/ld-linux-x86-64.so.2 "$root/usr/lib/"
ln "$root/bin/bench" "$root/bin/hog"
ln "$root/bin/bench" "$root/bin/pulse"
printf 'root:x:0:0::/:/bin/sh\ntest:x:1000:1000::/home/test:/bin/sh\n' >"$root/etc/passwd"
printf 'root:x:0:\ntest:x:1000:\n' >"$root/etc/group"
(cd "$root" && find . -print0 | cpio -o -0 -H newc --owner=0:0) >"$work/initramfs"

failed=0
for swap in ${SWAPS:-no yes}; do
    for job in ${JOBS:-spike leak multi outside chain}; do
        for mode in $modes; do
            # Two helpful actions in a row. Only the guard does this, and with
            # swap it would first wait for swap to fill.
            if [ "$job" = chain ] && [ "$swap-$mode" != no-guard ]; then continue; fi
            test "$(awk '/MemAvailable:/ {print $2}' /proc/meminfo)" -gt 4194304
            log=$work/$swap-$job-$mode.log
            ram=1024
            if [ "$job" = chain ]; then ram=2048; fi
            echo "Booting $swap-$job-$mode"
            set -- -accel kvm -cpu host -smp 2 -m "$ram" -no-reboot -nodefaults -display none -serial stdio -nic none \
                -smbios type=1,product=NeroCore-Test-Guest -kernel "$KERNEL" -initrd "$work/initramfs" \
                -append "console=ttyS0 quiet panic=1 nerocore_vm_test=1 zswap.enabled=0 mode=$mode job=$job swap=$swap swap_percent=${SWAP_PERCENT:-10}"
            if [ -n "${QEMU_DATA:-}" ]; then set -- "$@" -L "$QEMU_DATA"; fi
            if [ "$swap" = yes ]; then
                disk=$work/$job-$mode.swap
                truncate -s 256M "$disk"
                set -- "$@" -drive "if=virtio,format=raw,file=$disk"
            fi
            if ! timeout 35 env LD_LIBRARY_PATH="${QEMU_LIB:-}" "$QEMU" "$@" >"$log" 2>&1 ||
                ! grep -q "RESULT $mode $job .*recovered=Some.*protected_ok=true service_ok=true" "$log" ||
                ! grep -q 'PULSE max_us=' "$log" ||
                { [ "$job" = chain ] && ! grep -q 'RESULT guard chain ended=2 ' "$log"; }; then
                echo "Incomplete or failed case, see $log" >&2
                tail -12 "$log"
                failed=1
            else
                grep -E 'PULSE max_us=|KERNEL oom_kill|^RESULT' "$log"
            fi
            if [ "$swap" = yes ]; then truncate -s 0 "$disk"; fi
        done
    done
done
exit "$failed"
