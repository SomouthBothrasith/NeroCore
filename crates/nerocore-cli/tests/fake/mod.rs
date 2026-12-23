//! Stand-ins for systemd and the cgroup folder.
use nerocore_platform::linux::limit::Host;
use std::{fs, os::unix::fs::MetadataExt, path::PathBuf};

/// Creates the scope folder from its arguments, joins it by name and becomes
/// the program, as systemd-run does.
const SYSTEMD_RUN: &str = r#"
here=$(dirname "$0")
if [ "$1" = --version ]; then cat "$here/version"; exit; fi
printf '%s\n' "$@" >"$here/args"
[ ! -f "$here/refuse" ] || exit 1
while [ "$1" != -- ]; do
    case $1 in
    --unit=*) scope="$here/slice/${1#--unit=}"; mkdir "$scope"; echo $$ >"$scope/cgroup.procs" ;;
    --property=MemoryMax=*) echo "${1##*=}" >"$scope/memory.max" ;;
    --property=MemoryHigh=*) echo "${1##*=}" >"$scope/memory.high" ;;
    --property=MemorySwapMax=*) echo "${1##*=}" >"$scope/memory.swap.max" ;;
    esac
    shift
done
shift
[ ! -f "$here/no-limit" ] || echo max >"$scope/memory.max"
printf 'oom 0\noom_kill 0\n' >"$scope/memory.events"
cp "$scope/memory.events" "$scope/memory.events.local"
rm -f "$here/scope"
ln -s "$scope" "$here/scope"
exec "$@"
"#;

pub const SYSTEMCTL: &str = r#"
here=$(dirname "$0")
[ "$1 $2 $3" = "--user --no-pager --no-ask-password" ] || exit 9
shift 3
echo "$*" >>"$here/log"
case $1 in
show-environment) cat "$here/env" ;;
show) cat "$here/show" ;;
esac
"#;

pub struct Fake {
    pub dir: tempfile::TempDir,
    uid: u32,
}

impl Fake {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let uid = fs::metadata("/proc/self").unwrap().uid();
        let fake = Self { dir, uid };
        let slice = fake.manager().join("app.slice");
        fs::create_dir_all(&slice).unwrap();
        std::os::unix::fs::symlink(&slice, fake.path("slice")).unwrap();
        fs::write(fake.manager().join("cgroup.controllers"), "cpu memory\n").unwrap();
        fake.write("cgroup.controllers", "cpu memory\n");
        fake.write("systemd-run", SYSTEMD_RUN);
        fake.write("systemctl", SYSTEMCTL);
        fake.write("version", "systemd 262 (262.2-1-arch)\n+PAM\n");
        fake.write("env", &format!("XDG_RUNTIME_DIR=/run/user/{uid}\n"));
        fake.write(
            "show",
            "LoadState=not-found\nActiveState=inactive\nResult=success\n",
        );
        fake
    }
    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    pub fn write(&self, name: &str, text: &str) {
        fs::write(self.path(name), text).unwrap();
    }
    pub fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap_or_default()
    }
    pub fn manager(&self) -> PathBuf {
        let uid = self.uid;
        self.path(&format!("user.slice/user-{uid}.slice/user@{uid}.service"))
    }
    /// `program` must call `limit::gate` first.
    pub fn host(&self, program: PathBuf) -> Host {
        Host {
            systemd_run: vec!["sh".into(), self.path("systemd-run").into()],
            systemctl: vec!["sh".into(), self.path("systemctl").into()],
            cgroup: self.dir.path().into(),
            gate: vec![program.into(), "--limit-gate".into()],
            runtime_dir: Some(format!("/run/user/{}", self.uid).into()),
            bus: None,
        }
    }
}
