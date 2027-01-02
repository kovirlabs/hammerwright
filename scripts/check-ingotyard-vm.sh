#!/bin/sh
# A real first boot of a pinned cloud image (deploy/ingotyard; DECISIONS.md,
# "Ingotyard: first boots of the cloud images in QEMU"). In QEMU, in a
# throwaway container, for Debian 13 or Rocky Linux 10:
#
#   - the image pinned in deploy/ingotyard/tofu/proxmox/images.json is
#     downloaded and refused unless its checksum matches;
#   - it boots with deploy/ingotyard/cloud-init/user-data.yml on a NoCloud
#     seed, on the hardware the OpenTofu configuration gives a VM (q35, the
#     seed on ide0, virtio-scsi, the system's default cpu_type), and
#     cloud-init itself runs the role, without an error;
#   - a page and the engine's admin answer through Caddy, asked from outside
#     the guest, so through its firewall;
#   - the README's command prints the first administrator's setup link;
#   - the site answers again after the guest has restarted, when nobody has
#     logged in to start anything;
#   - after the restart the site runs in the sites' slice with its limits,
#     and the supervisor runs, may set a site's property and may not stop a
#     site (its polkit rule);
#   - Rocky Linux: SELinux is enforcing, Caddy is confined, and the audit log
#     has no denial since the image's first boot;
#   - with `tofu` on PATH, after that: a second guest boots the user data and
#     static network settings of deploy/ingotyard/tofu/proxmox, its login
#     works, and its guest agent hands over cloud-init's result, which is
#     what `tofu apply` waits for. Without tofu that is printed as skipped.
#
# For the test only, the user data is given this checkout's role and a local
# engine instead of the release's: a second CD holds the archive and a git
# repository with this deploy/ folder under the tag INGOTYARD_REF names.
#
# Needs docker and a network connection (the image, the distribution's
# packages, ansible-core, Caddy). No root, no bridge, no port on this
# machine: QEMU's user-mode network, inside the container. With /dev/kvm it
# takes about five minutes (both systems may run at once); without, QEMU emulates the processor, the limits are
# longer, and it says so.
#
#   scripts/release.sh --dry-run --presets cms --targets x86_64-unknown-linux-musl
#   scripts/check-ingotyard-vm.sh [debian|rocky]
#
#   HAMMERWRIGHT_ENGINE     a static engine with the cms preset
#                           (target/x86_64-unknown-linux-musl/release/engine)
#   HAMMERWRIGHT_VM_IMAGES  where downloaded images are kept (target/vm-images)
#   HAMMERWRIGHT_VM_ACCEL   tcg: emulate although /dev/kvm is there
set -eu
cd "$(dirname "$0")/.."
ROOT=$PWD
DISTRO="${1:-debian}"
# The two CPU types, as Proxmox VE gives them to QEMU: qemu64 and the flags
# of that x86-64 level.
V2=qemu64,+popcnt,+pni,+sse4.1,+sse4.2,+ssse3,+aes
V3=$V2,+avx,+avx2,+bmi1,+bmi2,+f16c,+fma,+abm,+movbe,+xsave
case "$DISTRO" in
  debian) OS=debian-13 LOGIN=debian CPU=$V2 CPU_TYPE=x86-64-v2-AES ;;
  rocky) OS=rocky-10 LOGIN=rocky CPU=$V3 CPU_TYPE=x86-64-v3 ;;
  *) echo "usage: scripts/check-ingotyard-vm.sh [debian|rocky]" >&2; exit 2 ;;
esac
NAME="wrought-test-ingotyard-vm-$DISTRO"
TOOLS=hammerwright-ingotyard-vm-test
ENGINE_SRC="${HAMMERWRIGHT_ENGINE:-$ROOT/target/x86_64-unknown-linux-musl/release/engine}"
IMAGES="${HAMMERWRIGHT_VM_IMAGES:-$ROOT/target/vm-images}"
TOFU="$ROOT/deploy/ingotyard/tofu/proxmox"

fail_setup() {
  echo "check-ingotyard-vm: $*" >&2
  exit 2
}
for tool in docker python3 git curl; do
  command -v "$tool" >/dev/null 2>&1 || fail_setup "needs $tool"
done
[ "$(uname -m)" = x86_64 ] || fail_setup "the pinned images are for x86-64"
[ -x "$ENGINE_SRC" ] ||
  fail_setup "no engine at $ENGINE_SRC: run scripts/release.sh --dry-run --presets cms --targets x86_64-unknown-linux-musl first"

mkdir -p "$ROOT/target"
WORK=$(mktemp -d "$ROOT/target/$NAME.XXXXXX")
# The guests' disks are in the container, so this removes everything.
# HAMMERWRIGHT_INGOTYARD_KEEP=1 keeps the container and its guests after a
# failure, to look inside; remove it by hand (docker rm -f).
FAILED=
cleanup() {
  rm -rf "$WORK"
  [ -z "$FAILED" ] || [ "${HAMMERWRIGHT_INGOTYARD_KEEP:-0}" != 1 ] || return 0
  docker rm -f "$NAME" >/dev/null 2>&1 || true
}
trap cleanup EXIT
trap 'exit 130' INT TERM
docker rm -f "$NAME" >/dev/null 2>&1 || true

n=0
ok() { n=$((n + 1)); echo "ok $n - $*"; }
fail() {
  FAILED=1
  echo "not ok - $*" >&2
  # What the guest said last, without its terminal colours.
  docker exec "$NAME" sh -c 'tail -n 25 "$(ls -t /vm/*/console.log | head -1)"' 2>/dev/null |
    sed 's/\x1b\[[0-9;?]*[a-zA-Z]//g' | tr -d '\r' | cut -c1-200 >&2 || true
  exit 1
}

# The image, kept between runs, checked at every one.
mkdir -p "$IMAGES"
set -- $(python3 -I -c '
import json, sys
i = json.load(open(sys.argv[1]))[sys.argv[2]]
print(i["url"], i["checksum"])' "$TOFU/images.json" "$OS")
URL=$1 CHECKSUM=$2 IMAGE="$IMAGES/${1##*/}"
case ${#CHECKSUM} in 128) SUMS=sha512sum ;; *) SUMS=sha256sum ;; esac
good() { echo "$CHECKSUM  $1" | "$SUMS" -c --status 2>/dev/null; }
if [ ! -f "$IMAGE" ] || ! good "$IMAGE"; then
  part=$(mktemp "$IMAGE.XXXXXX")
  curl -fsSL --retry 3 -o "$part" "$URL" || { rm -f "$part"; fail_setup "could not download $URL"; }
  good "$part" || { rm -f "$part"; fail "$URL does not have the pinned checksum"; }
  chmod 0644 "$part"
  mv "$part" "$IMAGE"
fi
ok "${IMAGE##*/} has its pinned checksum (${SUMS%sum})"

# A release archive laid out as scripts/release.sh makes them.
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
ARCHIVE="hammerwright-$VERSION-cms-x86_64-unknown-linux-musl"
mkdir -p "$WORK/stage/$ARCHIVE" "$WORK/release" "$WORK/src" "$WORK/seed"
cp "$ENGINE_SRC" "$WORK/stage/$ARCHIVE/engine"
cp LICENSE LICENSE-MIT LICENSE-APACHE "$WORK/stage/$ARCHIVE/"
tar -C "$WORK/stage" -cf - "$ARCHIVE" | gzip -1 >"$WORK/release/$ARCHIVE.tar.gz"
SUM=$(sha256sum "$WORK/release/$ARCHIVE.tar.gz" | cut -d' ' -f1)

# This checkout's deploy/ (tracked files, as they are now) as the repository
# ingotyard-apply clones, under the tag it asks for.
USER_DATA=deploy/ingotyard/cloud-init/user-data.yml
REF=$(sed -n 's/^ *INGOTYARD_REF=//p' "$USER_DATA")
git ls-files -z deploy | tar --null -T - -cf - | tar -C "$WORK/src" -xf -
(
  cd "$WORK/src"
  export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null
  git init -q -b main .
  git add deploy
  git -c user.name=check -c user.email=check@example.org commit -q -m check
  git tag "$REF"
)
git clone -q --bare "$WORK/src" "$WORK/release/repo.git"

# The user data with the release, its checksum and the role's source
# changed, and Caddy's own certificate authority. Everything else is as
# shipped; a line that is no longer there stops the check.
CD=/run/ingotyard-test
python3 -I - "$USER_DATA" "$WORK/seed/user-data" "$CD" "$ARCHIVE" "$SUM" <<'EOF'
import re, sys
src, dst, cd, archive, checksum = sys.argv[1:]
text = open(src).read()
for pattern, new in [
    (r"(?m)^( *)hammerwright_release_archive: .*$",
     rf"\1hammerwright_release_archive: {cd}/{archive}.tar.gz\n\1hammerwright_caddy_local_ca: true"),
    (r"(?m)^( *)hammerwright_release_sha256: .*$", rf'\1hammerwright_release_sha256: "{checksum}"'),
    (r"(?m)^( *)INGOTYARD_REPO=.*$", rf"\1INGOTYARD_REPO=file://{cd}/repo.git"),
]:
    text, count = re.subn(pattern, new, text)
    if count != 1:
        sys.exit(f"check-ingotyard-vm: {pattern} is in {src} {count} times")
open(dst, "w").write(text)
EOF
# The image's own user gets a key made for this run, and the second CD is
# mounted before the user data's commands run. Vendor data, so that the user
# data stays what an operator gives.
ssh-keygen -q -t ed25519 -N '' -C check-ingotyard-vm -f "$WORK/key"
cat >"$WORK/seed/vendor-data" <<EOF
#cloud-config
ssh_authorized_keys: ["$(cat "$WORK/key.pub")"]
bootcmd:
  - [mkdir, -p, $CD]
  - [mount, -o, ro, /dev/disk/by-label/INGOTYARD, $CD]
EOF
printf 'instance-id: role\nlocal-hostname: ingotyard-vm\n' >"$WORK/seed/meta-data"

# What `tofu apply` would give a VM. `tofu console` computes it without a
# provider's server or credentials.
SECOND=
if command -v tofu >/dev/null 2>&1; then
  SECOND=1
  mkdir "$WORK/tofu" "$WORK/seed-tofu"
  cp "$TOFU"/*.tf "$TOFU/images.json" "$TOFU/.terraform.lock.hcl" "$WORK/tofu/"
  (
    cd "$WORK/tofu"
    unset PROXMOX_VE_ENDPOINT PROXMOX_VE_API_TOKEN
    tofu init -backend=false -lockfile=readonly -no-color >/dev/null
    # QEMU's default MAC address and user-mode network; its DHCP would give 10.0.2.15.
    cat >terraform.tfvars <<EOF
os              = "$OS"
node_name       = "none"
ssh_public_keys = ["$(cat "$WORK/key.pub")"]
mac_address     = "52:54:00:12:34:56"
ipv4_address    = "10.0.2.50/24"
ipv4_gateway    = "10.0.2.2"
dns_servers     = ["10.0.2.3"]
EOF
    for f in user_data network_config; do
      echo "jsonencode(local.$f)" | tofu console -no-color |
        python3 -I -c 'import json, sys; print(json.loads(json.loads(sys.stdin.read())))' \
          >"$WORK/seed-tofu/$(echo "$f" | tr _ -)"
    done
  ) || fail "the OpenTofu configuration's user data could not be computed"
  cp "$WORK/seed/meta-data" "$WORK/seed-tofu/meta-data"
fi

# QEMU and what goes with it. libeatmydata: dpkg syncs every step, which
# takes minutes on a busy disk and protects nothing in an image like this.
docker build -q -t "$TOOLS" - >/dev/null <<'EOF'
FROM debian:13-slim
RUN apt-get update -qq \
 && apt-get install -y -qq --no-install-recommends libeatmydata1 >/dev/null \
 && export LD_PRELOAD=libeatmydata.so DEBIAN_FRONTEND=noninteractive \
 && apt-get install -y -qq --no-install-recommends qemu-system-x86 qemu-utils \
      xorriso openssh-client curl ca-certificates python3-minimal >/dev/null \
 && rm -rf /var/lib/apt/lists/*
EOF

# LIMIT: seconds for a first boot with the role. SSH_LIMIT: for a boot. They
# only end a run that hangs: with KVM the role took 130 to 440 s and a boot
# 25 to 60 s, and this allows several times the slowest.
ACCEL=tcg LIMIT=7200 SSH_LIMIT=1800 KVM=
if [ "${HAMMERWRIGHT_VM_ACCEL:-}" != tcg ] && [ -e /dev/kvm ] &&
  docker run --rm --device /dev/kvm "$TOOLS" sh -c ': <>/dev/kvm' 2>/dev/null; then
  ACCEL=kvm LIMIT=1800 SSH_LIMIT=600 KVM="--device /dev/kvm"
else
  echo "# /dev/kvm is not usable: QEMU emulates the processor, which takes many times longer (limit $((LIMIT / 60)) minutes)"
fi
# shellcheck disable=SC2086 # $KVM is empty or two words.
docker run -d --init --name "$NAME" $KVM -v "$IMAGE:/image.qcow2:ro" \
  "$TOOLS" sleep infinity >/dev/null
ct() { docker exec -i "$NAME" "$@"; }
ct mkdir -p /vm/role /vm/tofu
docker cp -q "$WORK/key" "$NAME:/vm/key"
docker cp -q "$WORK/release" "$NAME:/vm/release"
docker cp -q "$WORK/seed" "$NAME:/vm/role/seed"
[ -z "$SECOND" ] || docker cp -q "$WORK/seed-tofu" "$NAME:/vm/tofu/seed"
ct sh -c 'chown 0:0 /vm/key && chmod 0600 /vm/key'
iso() { ct xorriso -as mkisofs -quiet -r -J -V "$1" -o "$2" "$3" 2>/dev/null; }
iso INGOTYARD /vm/release.iso /vm/release

# boot <guest> <ssh port> <https port> [more QEMU arguments]
# The VM of tofu/proxmox/main.tf with its default sizes. Its disk may lose
# writes if QEMU itself dies (cache=unsafe), never when the guest restarts.
boot() {
  vm=/vm/$1 ssh_port=$2 https_port=$3
  addr=10.0.2.15 && [ "$1" = role ] || addr=10.0.2.50
  shift 3
  iso cidata "$vm/seed.iso" "$vm/seed"
  ct qemu-img create -q -f qcow2 -b /image.qcow2 -F qcow2 "$vm/disk.qcow2" 20G
  ct qemu-system-x86_64 -daemonize -pidfile "$vm/pid" -display none -vga std \
    -machine "q35,accel=$ACCEL" -cpu "$CPU" -smp 2 -m 4096 \
    -drive "if=none,id=disk,file=$vm/disk.qcow2,format=qcow2,cache=unsafe,discard=unmap" \
    -object iothread,id=io0 -device virtio-scsi-pci,id=scsi0,iothread=io0 \
    -device scsi-hd,bus=scsi0.0,drive=disk,bootindex=1 \
    -drive "if=none,id=seed,file=$vm/seed.iso,format=raw,media=cdrom,readonly=on" \
    -device ide-cd,bus=ide.0,drive=seed \
    -netdev "user,id=net0,hostfwd=tcp:127.0.0.1:$ssh_port-$addr:22,hostfwd=tcp:127.0.0.1:$https_port-$addr:443" \
    -device virtio-net-pci,netdev=net0 \
    -chardev "socket,id=agent,path=$vm/agent.sock,server=on,wait=off" \
    -device virtio-serial-pci -device virtserialport,chardev=agent,name=org.qemu.guest_agent.0 \
    -serial "file:$vm/console.log" "$@" 2>"$WORK/qemu.log" ||
    { tail -n 5 "$WORK/qemu.log" >&2; fail "QEMU did not start"; }
}
START=$(date +%s)
boot role 2201 8441 \
  -drive "if=none,id=release,file=/vm/release.iso,format=raw,media=cdrom,readonly=on" \
  -device ide-cd,bus=ide.1,drive=release

# sshto <user> <port> <command>
sshto() {
  to="$1@127.0.0.1" port=$2
  shift 2
  ct ssh -q -i /vm/key -p "$port" -o BatchMode=yes -o ConnectTimeout=5 \
    -o ServerAliveInterval=15 -o StrictHostKeyChecking=no \
    -o UserKnownHostsFile=/dev/null "$to" "$@" </dev/null
}
vm() { sshto "$LOGIN" 2201 "$@"; }
# until_up <limit> <command>...: until the command succeeds.
until_up() {
  end=$(($(date +%s) + $1))
  shift
  until "$@" >/dev/null 2>&1; do
    [ "$(date +%s)" -lt "$end" ] || return 1
    sleep 2
  done
}

until_up "$SSH_LIMIT" vm true || fail "$OS did not come up with its user data (no login after $SSH_LIMIT s)"
ok "$OS booted from the image on $CPU_TYPE; $(vm uname -r)"
# 0: done without an error or a warning. 2 is done with warnings.
rc=0
ct timeout "$LIMIT" ssh -q -i /vm/key -p 2201 -o BatchMode=yes -o ServerAliveInterval=15 \
  -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null "$LOGIN@127.0.0.1" \
  sudo cloud-init status --wait --long </dev/null >"$WORK/status.log" 2>&1 &
# In the background: a shell acts on a signal only between commands, or
# while it waits, and a cancelled run must not leave its guest running.
wait $! || rc=$?
if [ "$rc" != 0 ]; then
  cat "$WORK/status.log" >&2
  vm sudo journalctl --no-pager -o cat -n 40 -u ingotyard-apply 2>/dev/null | cut -c1-300 >&2 || true
  fail "cloud-init did not finish cleanly (status $rc)"
fi
ok "cloud-init ran the role: $(vm sudo journalctl --no-pager -o cat -u ingotyard-apply | grep 'localhost.*ok=' | tail -1 | sed 's/^localhost *: *//; s/  */ /g') ($(($(date +%s) - START)) s)"

# The site, asked from outside the guest and trusting only Caddy's own CA.
CA=/var/lib/caddy/.local/share/caddy/pki/authorities/local/root.crt
get() {
  ct curl -sS -o /dev/null -w '%{http_code}' --max-time 90 --cacert /vm/ca.crt \
    --connect-to blog.example.org:443:127.0.0.1:8441 "https://blog.example.org$1" 2>&1 || true
}
answers() { case "$(get /)" in 200) ;; *) false ;; esac; }
site_up() {
  until_up "$SSH_LIMIT" answers || fail "$1: / answers $(get /)"
  # The first request starts the engine; Caddy answers 503 if that takes
  # longer than it waits.
  until_up "$SSH_LIMIT" admin_answers || fail "$1: /admin (the engine) answers $(get /admin)"
  ok "$1: blog.example.org answers through Caddy (/ 200, /admin $(get /admin))"
}
admin_answers() { case "$(get /admin)" in 2* | 3*) ;; *) false ;; esac; }
until_up 60 vm sudo test -s "$CA" || fail "Caddy made no certificate authority"
vm sudo cat "$CA" >"$WORK/ca.crt"
docker cp -q "$WORK/ca.crt" "$NAME:/vm/ca.crt"
site_up "first boot"

# The README's command for the first administrator, as an operator runs it.
link=$(vm sudo systemd-run --wait --pipe --collect --quiet \
  -p User=hammerwright-blog -p Group=hammerwright-blog \
  -p EnvironmentFile=/etc/hammerwright/sites/blog.env \
  -p Environment=ENGINE_SITE_ID=blog -p WorkingDirectory=/srv/hammerwright/blog \
  /usr/local/bin/engine user create --site /srv/hammerwright/blog --email admin@example.org 2>&1) || true
case "$link" in
  *https://blog.example.org/*) ok "the README's command prints the first administrator's setup link" ;;
  *) fail "no setup link: $link" ;;
esac

# A restart from inside. The boot ID tells the new boot from the old one.
BOOT=$(vm cat /proc/sys/kernel/random/boot_id)
vm sudo systemctl reboot >/dev/null 2>&1 || true
restarted() {
  now=$(vm cat /proc/sys/kernel/random/boot_id) && [ -n "$now" ] && [ "$now" != "$BOOT" ]
}
until_up "$SSH_LIMIT" restarted || fail "the guest did not come back after its restart"
site_up "after a restart"

# What holds the sites, as it is after the restart.
SLICE=hammerwright-sites.slice SUP=hammerwright-supervisor SITE=hammerwright-site@blog.service
vm systemctl is-active --quiet "$SLICE" || fail "$SLICE is not active"
[ "$(vm systemctl show -P Slice "$SITE")" = "$SLICE" ] || fail "the site is not in $SLICE"
cg=/sys/fs/cgroup$(vm systemctl show -P ControlGroup "$SLICE")
max=$(vm cat "$cg/memory.max") swap=$(vm cat "$cg/memory.swap.max")
case "$max" in '' | *[!0-9]*) fail "$SLICE has no memory limit ($max)" ;; esac
[ "$swap" = 0 ] || fail "$SLICE may swap ($swap)"
ok "the site runs in $SLICE: $((max / 1048576)) MiB at most, no swap"
vm systemctl is-active --quiet "$SUP" || fail "the supervisor is not running"
as_sup() { vm sudo runuser -u "$SUP" -- systemctl --no-ask-password "$@" >/dev/null 2>&1; }
as_sup set-property --runtime "$SITE" CPUWeight=100 || fail "polkit refuses the supervisor a site's property"
! as_sup stop "$SITE" || fail "the supervisor's user may stop a site"
ok "the supervisor runs; its polkit rule lets it set a site's property and not stop the site"
# Only what the role and cloud-init set up: Rocky's rngd fails in any VM
# without a random number device.
failed=$(vm "systemctl list-units --failed --plain --no-legend 'hammerwright*' 'ingotyard*' 'caddy*' 'postgresql*' 'polkit*' 'cloud-*'")
[ -z "$failed" ] || fail "failed units: $failed"
ok "no unit of the host has failed"

if [ "$DISTRO" = rocky ]; then
  [ "$(vm getenforce)" = Enforcing ] || fail "SELinux is $(vm getenforce)"
  label=$(vm ps -o label= -C caddy)
  case "$label" in *:httpd_t:*) ;; *) fail "Caddy runs as $label" ;; esac
  vm systemctl is-active --quiet auditd || fail "auditd isn't running: no denial would be recorded"
  # ausearch without -ts reads the whole log, so the first boot as well. It
  # exits 1 both for "no matches" and for a log it can't read.
  denials=$(vm sudo ausearch --input-logs -m AVC,USER_AVC,SELINUX_ERR 2>&1 || true)
  [ "$denials" = "<no matches>" ] || {
    echo "$denials" | grep -v '^time\|^----' | sort -u | head -n 20 | cut -c1-300 >&2
    fail "SELinux denials"
  }
  ok "SELinux is enforcing, Caddy runs as httpd_t, and there is no denial since the first boot"
fi

# The second guest, once the first is off: on a host that is itself a virtual
# machine, four guests at once (this check for both systems) came to a
# standstill where two ran at full speed.
if [ -n "$SECOND" ]; then
  ct sh -c 'kill "$(cat /vm/role/pid)"'
  boot tofu 2202 8442
  until_up "$SSH_LIMIT" sshto deploy 2202 sudo -n true ||
    fail "no login with sudo as the OpenTofu configuration's user"
  ct python3 -I - /vm/tofu/agent.sock "$SSH_LIMIT" >"$WORK/agent.log" 2>&1 <<'EOF' ||
# /run/cloud-init/result.json through the guest agent, as the provider's
# bootstrap reads it: until it is there, then without errors in it.
import base64, json, socket, sys, time
path, limit = sys.argv[1], int(sys.argv[2])
def call(name, **arguments):
    f.write(json.dumps({"execute": name, "arguments": arguments}) + "\n")
    f.flush()
    return answer(f.readline())
def answer(line):
    reply = json.loads(line)
    if "error" in reply:
        raise OSError(reply["error"]["desc"])
    return reply["return"]
# A new connection for each try: until the agent runs nothing answers, and
# what was asked meanwhile is answered later. guest-sync's number tells our
# answer from those.
end = time.time() + limit
while True:
    try:
        s = socket.socket(socket.AF_UNIX)
        s.settimeout(5)
        s.connect(path)
        f = s.makefile("rw")
        number = time.time_ns() % 2**31
        f.write(json.dumps({"execute": "guest-sync", "arguments": {"id": number}}) + "\n")
        f.flush()
        while json.loads(f.readline()).get("return") != number:
            pass
        handle = call("guest-file-open", path="/run/cloud-init/result.json")
        break
    except (OSError, ValueError) as e:
        if time.time() > end:
            sys.exit(f"the guest agent: {e}")
        s.close()
        time.sleep(2)
text = base64.b64decode(call("guest-file-read", handle=handle)["buf-b64"])
call("guest-file-close", handle=handle)
errors = json.loads(text)["v1"]["errors"]
if errors:
    sys.exit(f"cloud-init's errors: {errors}")
addresses = [a["ip-address"] for i in call("guest-network-get-interfaces")
             for a in i.get("ip-addresses", []) if a["ip-address-type"] == "ipv4"]
if "10.0.2.50" not in addresses:
    sys.exit(f"the agent reports {addresses}")
EOF
    { tail -n 3 "$WORK/agent.log" >&2; fail "tofu apply would not see cloud-init finish"; }
  if [ "$DISTRO" = rocky ]; then
    denials=$(sshto deploy 2202 sudo ausearch --input-logs -m AVC,USER_AVC,SELINUX_ERR 2>&1 || true)
    [ "$denials" = "<no matches>" ] || fail "SELinux denials with the OpenTofu user data: $(echo "$denials" | grep -m 3 denied)"
  fi
  ok "the OpenTofu user data: login, static address, and cloud-init's result through the guest agent"
else
  echo "skipped - the OpenTofu configuration's user data: no tofu on PATH"
fi

echo "check-ingotyard-vm: $DISTRO ok ($(($(date +%s) - START)) s after the first power-on)"
