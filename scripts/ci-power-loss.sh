#!/usr/bin/env bash
# Ubuntu amd64. Extract the guest kernel without installing it on the runner.
set -euo pipefail
export LC_ALL=C
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
root=$tmp/guest
image=$(apt-cache depends linux-image-generic | awk '/Depends: linux-image-[0-9]/ && !found {print $2; found=1}')
[[ $image =~ ^linux-image-[0-9].*-generic$ ]]
version=${image#linux-image-}
(
    cd "$tmp"
    apt-get download "$image" "linux-modules-$version"
    for package in *.deb; do
        dpkg-deb -x "$package" "$root"
    done
)
kernel=$root/boot/vmlinuz-$version
chmod u+r "$kernel"
if [[ ! -e $root/lib ]]; then ln -s usr/lib "$root/lib"; fi
depmod -b "$root" "$version"
for driver in virtio_pci virtio_blk ext4; do
    modprobe -d "$root" -S "$version" --show-depends --ignore-install "$driver"
done | awk '$1 == "insmod" && !seen[$2]++ { print $2 }' > "$tmp/drivers"

modules=()
while read -r file; do
    case "$file" in
        *.ko.zst) zstd -dc "$file" > "${file%.zst}"; file=${file%.zst} ;;
        *.ko) ;;
        *) echo "Unexpected module: $file" >&2; exit 1 ;;
    esac
    modules+=(--module "$file")
done < "$tmp/drivers"

python3 scripts/verify-power-loss.py "$kernel" "${modules[@]}" \
    --device-cache --strace "$(command -v strace)" --busybox "$(command -v busybox)" --lib-dir /usr/lib/x86_64-linux-gnu
