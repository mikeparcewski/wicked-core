//! Worker admission across a managed tag that moves (G22 live defect): stage under a candidate,
//! promote after proof, keep the proven image, admit it by id. A stateful stub runtime stands in
//! for docker: tags and image ids live as files, so the tests observe real tag movement.
use super::*;
use crate::image_archive::tests::image_tar;

const CLI: &str = "claude";

fn safe(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn id(c: char) -> String {
    format!("sha256:{}", c.to_string().repeat(64))
}

fn keep(c: char) -> String {
    format!("wicked-seat-keep-{CLI}:keep-{}", c.to_string().repeat(64))
}

const STUB: &str = r#"#!/bin/sh
S='@S@'
echo "$*" >> "$S/calls"
safe() { printf %s "$1" | tr -c 'A-Za-z0-9._-' '_'; }
resolve() {
  f="$S/tags/$(safe "$1")"
  if [ -f "$f" ]; then
    read t i < "$f"; echo "$i"; return 0
  fi
  h="${1#sha256:}"
  if [ -f "$S/ids/$h" ]; then echo "sha256:$h"; return 0; fi
  return 1
}
last=; for a in "$@"; do last=$a; done
case "$1" in
version) echo 27;;
image)
  case "$2" in
  inspect)
    i=$(resolve "$last") || { echo "Error: No such image" >&2; exit 1; }
    case "$*" in *'json .Config'*) echo "$i {}";; *) echo "$i";; esac;;
  ls)
    for f in "$S"/tags/*; do
      [ -f "$f" ] || continue
      read t i < "$f"
      case "$t" in "$last":*) echo "$t";; esac
    done;;
  rm)
    f="$S/tags/$(safe "$3")"
    [ -f "$f" ] || exit 1
    read t i < "$f"; rm -f "$f"
    left=0
    for g in "$S"/tags/*; do
      [ -f "$g" ] || continue
      read t2 i2 < "$g"
      [ "$i2" = "$i" ] && left=1
    done
    [ "$left" = 0 ] && rm -f "$S/ids/${i#sha256:}"
    exit 0;;
  *) exit 98;;
  esac;;
tag)
  i=$(resolve "$2") || exit 1
  if [ -f "$S/watch" ] && [ "$(safe "$3")" = "$(cat "$S/watch")" ]; then
    ls "$S/tags" | grep keep- > "$S/at_rotation"
    echo "$3" >> "$S/rotations"
  fi
  printf '%s %s\n' "$3" "$i" > "$S/tags/$(safe "$3")";;
build)
  [ -f "$S/fail-build" ] && { echo boom >&2; exit 1; }
  name=; prev=; for a in "$@"; do [ "$prev" = -t ] && name=$a; prev=$a; done
  cat > /dev/null
  n=$(head -n 1 "$S/queue")
  [ -n "$n" ] || exit 1
  tail -n +2 "$S/queue" > "$S/queue.tmp"; mv "$S/queue.tmp" "$S/queue"
  touch "$S/ids/$n"
  printf '%s sha256:%s\n' "$name" "$n" > "$S/tags/$(safe "$name")";;
save) cat "$S/archive-${2#sha256:}.tar";;
run)
  case "$*" in *"--entrypoint=claude "*)
    [ -f "$S/no-cli" ] && exit 127
    echo 1.0.0; exit 0;;
  esac
  cat > /dev/null
  if [ -f "$S/no-node" ]; then echo 'exec: "node": not found' >&2; exit 127; fi
  if [ -f "$S/watch" ]; then cp "$S/tags/$(cat "$S/watch")" "$S/during" 2>/dev/null; fi
  if [ -f "$S/rival" ]; then
    read rt ri < "$S/rival"
    touch "$S/ids/${ri#sha256:}"
    printf '%s %s\n' "$rt" "$ri" > "$S/tags/$(safe "$rt")"
  fi
  if [ -f "$S/once.json" ]; then cat "$S/once.json"; rm "$S/once.json"; exit 1; fi
  if [ -f "$S/stall" ]; then
    cat "$S/stall"
    if [ -f "$S/stall-once" ]; then rm "$S/stall" "$S/stall-once"; fi
    exec sleep 600
  fi
  if [ -f "$S/flood" ]; then head -c 40000 /dev/zero; exit 0; fi
  if [ -f "$S/fail-proof" ]; then echo '{"ok":false,"reason":"probe failed"}'; exit 1; fi
  cat "$S/probe.json";;
*) exit 98;;
esac
"#;

struct Rig {
    _dir: super::super::RemoveOnDrop,
    rt: Runtime,
    s: PathBuf,
    base: SeatBase,
    saved: Vec<(String, Option<std::ffi::OsString>)>,
    _env: std::sync::RwLockWriteGuard<'static, ()>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        for (k, v) in self.saved.drain(..) {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
    }
}

impl Rig {
    fn new() -> Rig {
        let env = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|p| p.into_inner());
        let dir = super::super::RemoveOnDrop(
            std::env::temp_dir().join(format!("admission-{}", uuid::Uuid::new_v4().simple())),
        );
        let s = dir.0.join("stub");
        let home = dir.0.join("home");
        for d in ["tags", "ids"] {
            fs::create_dir_all(s.join(d)).unwrap();
        }
        fs::create_dir_all(&home).unwrap();
        let keys = [
            "WICKED_WORKER_HOME".to_string(),
            super::super::NETWORK_ENV.to_string(),
            super::super::BASE_IMAGE_ENV.to_string(),
        ]
        .into_iter()
        .chain(super::super::seat_clis().map(|c| format!("WICKED_SEAT_IMAGE_{}", c.to_uppercase())))
        .collect::<Vec<_>>();
        let saved = keys
            .iter()
            .map(|k| (k.clone(), std::env::var_os(k)))
            .collect::<Vec<_>>();
        for k in &keys {
            std::env::remove_var(k);
        }
        std::env::set_var("WICKED_WORKER_HOME", &home);
        for c in "123456789abcdef".chars() {
            let hex = c.to_string().repeat(64);
            let manifest =
                serde_json::to_vec(&json!([{"Config": format!("{hex}.json"), "Layers": []}]))
                    .unwrap();
            fs::write(
                s.join(format!("archive-{hex}.tar")),
                image_tar(&[
                    ("manifest.json", b'0', &manifest, ""),
                    (&format!("{hex}.json"), b'0', b"{}", ""),
                ]),
            )
            .unwrap();
        }
        let stub = dir.0.join("docker");
        crate::test_env::install_stub(&stub, &STUB.replace("@S@", &s.display().to_string()));
        let rig = Rig {
            rt: Runtime::answering(stub),
            base: SeatBase::from_env(),
            s,
            _dir: dir,
            saved,
            _env: env,
        };
        fs::write(rig.s.join("queue"), "").unwrap();
        rig.probe();
        // The checks floor image the seat builds on is already here.
        rig.set_tag(&rig.base.image.clone(), 'b');
        rig
    }

    fn probe(&self) {
        let version = seat_package(CLI).unwrap().version().unwrap().to_string();
        let checks: Vec<_> = required_checks(CLI);
        fs::write(
            self.s.join("probe.json"),
            json!({"ok":true,"version":version,"checks":checks}).to_string(),
        )
        .unwrap();
    }

    fn queue(&self, ids: &str) {
        let lines: String = ids
            .chars()
            .map(|c| format!("{}\n", c.to_string().repeat(64)))
            .collect();
        fs::write(self.s.join("queue"), lines).unwrap();
    }

    fn set_tag(&self, tag: &str, c: char) {
        fs::write(self.s.join("ids").join(c.to_string().repeat(64)), "").unwrap();
        fs::write(
            self.s.join("tags").join(safe(tag)),
            format!("{tag} {}\n", id(c)),
        )
        .unwrap();
    }

    fn delete_image(&self, c: char) {
        let _ = fs::remove_file(self.s.join("ids").join(c.to_string().repeat(64)));
        for f in fs::read_dir(self.s.join("tags")).unwrap().flatten() {
            if fs::read_to_string(f.path()).unwrap().contains(&id(c)) {
                fs::remove_file(f.path()).unwrap();
            }
        }
    }

    fn flag(&self, name: &str, on: bool) {
        let p = self.s.join(name);
        if on {
            fs::write(p, "x\n").unwrap();
        } else {
            let _ = fs::remove_file(p);
        }
    }

    fn tag_id(&self, tag: &str) -> Option<String> {
        let line = fs::read_to_string(self.s.join("tags").join(safe(tag))).ok()?;
        line.split_whitespace().nth(1).map(str::to_string)
    }

    fn tags_in(&self, repo: &str) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(self.s.join("tags"))
            .unwrap()
            .flatten()
            .filter_map(|f| {
                let t = fs::read_to_string(f.path()).ok()?;
                let name = t.split_whitespace().next()?.to_string();
                name.starts_with(&format!("{repo}:")).then_some(name)
            })
            .collect();
        v.sort();
        v
    }

    fn calls(&self) -> String {
        fs::read_to_string(self.s.join("calls")).unwrap_or_default()
    }

    fn release(&self) -> Release {
        Release {
            package: package_name(CLI).unwrap().to_owned(),
            version: seat_package(CLI).unwrap().version().unwrap().into(),
            integrity: format!(
                "sha512-{}",
                base64::engine::general_purpose::STANDARD.encode([21u8; 64])
            ),
        }
    }

    /// The tag a managed seat of `r` is published under.
    fn active(&self, r: &Release) -> String {
        super::super::seat_release_tag(CLI, &self.base.image, None, &[], Some(r)).unwrap()
    }

    fn proof_of(&self, r: &Release, c: char, age: u64) -> Proof {
        Proof {
            cli: CLI.into(),
            image_id: id(c),
            version: r.version.clone(),
            contract: contract(CLI),
            checked_at: now() - age,
            checks: required_checks(CLI)
                .into_iter()
                .map(str::to_owned)
                .collect(),
        }
    }

    /// A saved selection of `r` at `tag` proving image `c`, receipt aged `age` seconds.
    fn seed(&self, r: &Release, tag: &str, c: char, age: u64) {
        self.set_tag(tag, c);
        let p = self.proof_of(r, c, age);
        save(&receipt_path(CLI, &id(c)).unwrap(), &p).unwrap();
        save(
            &lock_path(CLI).unwrap(),
            &Selection {
                tag: tag.into(),
                release: r.clone(),
                proof: p,
            },
        )
        .unwrap();
    }

    fn selection(&self) -> Option<Selection> {
        selected(CLI)
    }

    fn update(&self, r: &Release, fetch: bool) -> (Result<(), String>, Value) {
        let path = lock_path(CLI).unwrap();
        let lock = exclusive(&path, false).unwrap();
        let mut out = json!({});
        let result = apply_release(
            &self.rt,
            CLI,
            &self.base,
            &path,
            &lock,
            r.clone(),
            fetch,
            &mut out,
        );
        (result, out)
    }

    fn arm(&self, tag: &str) -> Result<ImageFacts, (FloorUnarmed, String)> {
        let facts = inspect_seat_image(&self.rt, tag).unwrap();
        check_seat_image(&facts, &[]).unwrap();
        admit_resolving(&self.rt, CLI, tag, facts, &[]).map(|(facts, _)| facts)
    }

    fn arm_note(&self, tag: &str) -> Option<String> {
        let facts = inspect_seat_image(&self.rt, tag).unwrap();
        admit_resolving(&self.rt, CLI, tag, facts, &[]).unwrap().1
    }
}

#[test]
fn proof_failure_leaves_the_active_tag_and_the_selection_untouched() {
    let rig = Rig::new();
    let r = rig.release();
    let tag = rig.active(&r);
    rig.seed(&r, &tag, '1', 60);
    rig.set_tag(&tag, '3');
    rig.queue("2");
    rig.flag("fail-proof", true);
    let (result, _) = rig.update(&r, false);
    assert!(result.is_err());
    assert_eq!(rig.tag_id(&tag), Some(id('3')), "{}", rig.calls());
    let s = rig.selection().unwrap();
    assert_eq!((s.tag, s.proof.image_id), (tag.clone(), id('1')));
    assert!(rig
        .tags_in(tag.rsplit_once(':').unwrap().0)
        .iter()
        .all(|t| !t.contains("cand-")));
}

#[test]
fn a_failed_stage_leaves_the_active_tag_and_the_selection_untouched() {
    let rig = Rig::new();
    let r = rig.release();
    let tag = rig.active(&r);
    rig.seed(&r, &tag, '1', 60);
    rig.set_tag(&tag, '3');
    rig.flag("fail-build", true);
    let (result, _) = rig.update(&r, false);
    assert!(result
        .unwrap_err()
        .contains("Could not install the latest worker"));
    assert_eq!(rig.tag_id(&tag), Some(id('3')));
    assert_eq!(rig.selection().unwrap().proof.image_id, id('1'));
}

#[test]
fn the_active_tag_moves_only_after_the_candidate_passed_its_proof() {
    let rig = Rig::new();
    let r = rig.release();
    let tag = rig.active(&r);
    rig.seed(&r, &tag, '1', 60);
    // The tag drifted (an outside rebuild) so the updater has to stage and promote.
    rig.set_tag(&tag, '3');
    rig.queue("2");
    fs::write(rig.s.join("watch"), safe(&tag)).unwrap();
    let (result, out) = rig.update(&r, false);
    result.unwrap();
    assert_eq!(out["update"], "current");
    // While the probe ran the active tag still named what it named before staging.
    let during = fs::read_to_string(rig.s.join("during")).unwrap();
    assert!(
        during.contains(&id('3')) && !during.contains(&id('2')),
        "{during}"
    );
    assert_eq!(rig.tag_id(&tag), Some(id('2')));
    let s = rig.selection().unwrap();
    assert_eq!((s.tag, s.proof.image_id), (tag, id('2')));
}

#[test]
fn a_keep_tag_exists_before_the_tag_rotates_and_keep_tags_stay_bounded() {
    let rig = Rig::new();
    let r = rig.release();
    let tag = rig.active(&r);
    rig.seed(&r, &tag, '1', 60);
    fs::write(rig.s.join("watch"), safe(&tag)).unwrap();
    // Three generations; before each, the tag drifts under the selection.
    for (drift, built) in [('8', '2'), ('9', '3'), ('a', '4')] {
        rig.set_tag(&tag, drift);
        rig.queue(&built.to_string());
        let selected_before = rig.selection().unwrap().proof.image_id;
        rig.update(&r, false).0.unwrap();
        let at_rotation = fs::read_to_string(rig.s.join("at_rotation")).unwrap();
        let wanted = safe(&format!(
            "wicked-seat-keep-{CLI}:keep-{}",
            &selected_before[7..]
        ));
        assert!(at_rotation.contains(&wanted), "{at_rotation}");
        let keeps = rig.tags_in(&format!("wicked-seat-keep-{CLI}"));
        assert_eq!(keeps.len(), 2, "{keeps:?}");
        assert!(keeps.contains(&format!(
            "wicked-seat-keep-{CLI}:keep-{}",
            &rig.selection().unwrap().proof.image_id[7..]
        )));
        assert!(keeps.contains(&format!(
            "wicked-seat-keep-{CLI}:keep-{}",
            &selected_before[7..]
        )));
    }
}

#[test]
fn a_moved_tag_admits_and_pins_the_selected_proven_image_by_id() {
    for offline in [false, true] {
        let rig = Rig::new();
        if offline {
            std::env::set_var(super::super::NETWORK_ENV, "none");
        }
        let r = rig.release();
        let tag = rig.active(&r);
        rig.seed(&r, &tag, '1', 60);
        // The refresh moved the tag to another image; the proven one is still here by its id.
        rig.set_tag(&tag, '2');
        rig.set_tag(&keep('1'), '1');
        let admitted = rig.arm(&tag).expect("the proven image admits");
        assert_eq!(admitted.id, id('1'));
        let pin = super::super::pin_seat_image(&rig.rt, &tag, &admitted.id).unwrap();
        assert_eq!(rig.tag_id(pin.tag()), Some(id('1')));
        assert_eq!(rig.tag_id(&tag), Some(id('2')));
    }
}

#[test]
fn a_moved_tag_with_the_selected_image_deleted_is_refused() {
    let rig = Rig::new();
    let r = rig.release();
    let tag = rig.active(&r);
    rig.seed(&r, &tag, '1', 60);
    rig.set_tag(&tag, '2');
    rig.delete_image('1');
    let (reason, refused) = rig.arm(&tag).unwrap_err();
    assert_eq!(reason, FloorUnarmed::SeatImageUpdateRequired);
    assert!(
        refused.contains("wicked-core seat-image update claude"),
        "{refused}"
    );
    assert!(!refused.contains("seat-image build"), "{refused}");
    assert!(
        refused.contains("The managed worker image changed"),
        "{refused}"
    );
}

#[test]
fn an_expired_receipt_or_a_mismatched_version_or_contract_is_refused() {
    for case in ["expired", "version", "contract"] {
        let rig = Rig::new();
        let r = rig.release();
        let tag = rig.active(&r);
        rig.seed(
            &r,
            &tag,
            '1',
            if case == "expired" { MAX_AGE + 5 } else { 60 },
        );
        if case != "expired" {
            let mut p = rig.proof_of(&r, '1', 60);
            if case == "version" {
                p.version = "99.0.0".into();
            } else {
                p.contract = "yesterday".into();
            }
            save(&receipt_path(CLI, &id('1')).unwrap(), &p).unwrap();
        }
        rig.set_tag(&tag, '2');
        let (reason, refused) = rig.arm(&tag).unwrap_err();
        assert_eq!(reason, FloorUnarmed::SeatImageUpdateRequired);
        assert!(
            refused.contains("The managed worker image changed"),
            "{case}: {refused}"
        );
    }
}

#[test]
fn a_revoked_or_invalid_selection_never_admits_the_old_image() {
    for case in ["downgraded", "bad checksum", "wrong cli proof"] {
        let rig = Rig::new();
        let r = rig.release();
        let tag = rig.active(&r);
        rig.seed(&r, &tag, '1', 60);
        let mut s: Selection = read(&lock_path(CLI).unwrap()).unwrap();
        match case {
            "downgraded" => s.release.version = "0.0.1".into(),
            "bad checksum" => s.release.integrity = "sha512-nope".into(),
            _ => s.proof.cli = "codex".into(),
        }
        save(&lock_path(CLI).unwrap(), &s).unwrap();
        assert!(selected(CLI).is_none(), "{case}");
        rig.set_tag(&tag, '2');
        // With no valid selection today's contract holds: the tag's own proven image admits.
        let admitted = rig.arm(&tag).unwrap();
        assert_eq!(admitted.id, id('2'), "{case}");
    }
}

#[test]
fn a_second_updater_is_locked_out_and_never_overwrites_the_first_promotion() {
    let rig = Rig::new();
    let r = rig.release();
    let tag = rig.active(&r);
    rig.seed(&r, &tag, '1', 60);
    rig.set_tag(&tag, '3');
    // One updater per CLI: a second one cannot take the lock while the first holds it.
    let held = exclusive(&lock_path(CLI).unwrap(), false).unwrap();
    let second = exclusive(&lock_path(CLI).unwrap(), false).err().unwrap();
    assert!(second.contains("already running"));
    drop(held);
    // A rival promoted its own image while this updater proved its candidate: compare-and-swap
    // refuses, leaves the rival's tag in place and does not retag back.
    rig.queue("2");
    fs::write(rig.s.join("rival"), format!("{tag} {}\n", id('7'))).unwrap();
    fs::write(rig.s.join("watch"), safe(&tag)).unwrap();
    let (result, _) = rig.update(&r, false);
    assert!(result.is_err());
    assert_eq!(rig.tag_id(&tag), Some(id('7')));
    assert_eq!(rig.selection().unwrap().proof.image_id, id('1'));
    assert!(!rig.s.join("rotations").exists(), "{}", rig.calls());
}

#[test]
fn unmanaged_overrides_are_unchanged() {
    let rig = Rig::new();
    let r = rig.release();
    let tag = rig.active(&r);
    rig.seed(&r, &tag, '1', 60);
    rig.set_tag(&tag, '2');
    rig.set_tag(&keep('1'), '1');
    std::env::set_var("WICKED_SEAT_IMAGE_CLAUDE", &tag);
    // The operator's image is admitted as itself; the managed selection is never consulted.
    assert_eq!(rig.arm(&tag).unwrap().id, id('2'));
}

#[test]
fn a_failed_managed_check_keeps_its_reason_and_names_commands_that_help() {
    let rig = Rig::new();
    let tag = seat_tag_on(&rig.rt, CLI, &SeatBase::from_env(), &[]).unwrap();
    rig.set_tag(&tag, '3');
    rig.flag("fail-proof", true);
    let (why, detail) = rig.arm(&tag).unwrap_err();
    assert_eq!(why.as_str(), "seat_image_check_failed");
    assert!(why.keeps_arm_detail());
    assert!(
        detail.starts_with("Worker check failed at probe failed."),
        "{detail}"
    );
    assert!(detail.contains("seat-image check claude"), "{detail}");
    assert!(!detail.contains("seat-image build"), "{detail}");
    // The sign-in says the same.
    assert_eq!(admit(&rig.rt, CLI, &tag, &id('3')).unwrap_err(), detail);
    // No command checks an image made for one repository, so none is named.
    let layered = format!("{tag}-layers");
    rig.set_tag(&layered, '4');
    let (_, detail) = rig.arm(&layered).unwrap_err();
    assert!(detail.starts_with("Worker check failed at"), "{detail}");
    assert!(detail.contains("retry the job"), "{detail}");
    assert!(!detail.contains("seat-image check"), "{detail}");
}

#[test]
fn an_operator_image_that_fails_the_check_is_used_with_a_warning() {
    let rig = Rig::new();
    std::env::set_var("WICKED_SEAT_IMAGE_CLAUDE", "own:1");
    rig.set_tag("own:1", 'd');
    rig.flag("no-node", true);
    assert_eq!(rig.arm("own:1").unwrap().id, id('d'));
    let note = rig.arm_note("own:1").unwrap();
    assert!(note.contains("WICKED_SEAT_IMAGE_CLAUDE"), "{note}");
    assert!(note.contains("The isolated check could not run"), "{note}");
    assert!(admit(&rig.rt, CLI, "own:1", &id('d')).is_ok());
    // The failed check is kept for the day: warned each time, exercised once.
    assert_eq!(rig.calls().matches("--entrypoint=node").count(), 1);
    // A check that passes later ends the warning.
    rig.flag("no-node", false);
    prove_image(&rig.rt, CLI, "own:1", true).unwrap();
    assert_eq!(rig.arm_note("own:1"), None);
}

#[test]
fn an_operator_image_without_the_cli_is_refused_by_name() {
    let rig = Rig::new();
    std::env::set_var("WICKED_SEAT_IMAGE_CLAUDE", "own:2");
    rig.set_tag("own:2", 'e');
    rig.flag("no-node", true);
    rig.flag("no-cli", true);
    let (why, detail) = rig.arm("own:2").unwrap_err();
    assert_eq!(why.as_str(), "seat_image_check_failed");
    assert!(detail.contains("WICKED_SEAT_IMAGE_CLAUDE"), "{detail}");
    assert!(!detail.contains("seat-image build"), "{detail}");
}

#[test]
fn the_equal_id_path_and_a_cli_without_a_selection_are_unchanged() {
    let rig = Rig::new();
    let r = rig.release();
    let tag = rig.active(&r);
    rig.seed(&r, &tag, '1', 60);
    assert_eq!(rig.arm(&tag).unwrap().id, id('1'));
    assert!(rig.tags_in(&format!("wicked-seat-keep-{CLI}")).is_empty());
    fs::remove_file(lock_path(CLI).unwrap()).unwrap();
    rig.set_tag(&tag, '2');
    assert_eq!(rig.arm(&tag).unwrap().id, id('2'));
}

#[test]
fn stale_keep_tags_are_removed_only_when_they_are_this_updaters_own() {
    let rig = Rig::new();
    let r = rig.release();
    let tag = rig.active(&r);
    rig.seed(&r, &tag, '1', 60);
    rig.set_tag(&tag, '3');
    rig.queue("2");
    let stale = keep('5');
    let foreign = [
        "wicked-seat-keep-claude:mine".to_string(),
        "someone/else:keep-".to_string() + &"6".repeat(64),
        format!("wicked-seat-keep-codex:keep-{}", "6".repeat(64)),
        format!("wicked-seat-claude:id-{}", "6".repeat(64)),
    ];
    rig.set_tag(&stale, '5');
    for (n, t) in foreign.iter().enumerate() {
        rig.set_tag(t, if n == 0 { '6' } else { 'c' });
    }
    rig.update(&r, false).0.unwrap();
    assert_eq!(rig.tag_id(&stale), None);
    for t in &foreign {
        assert!(rig.tag_id(t).is_some(), "{t} was removed");
    }
    assert!(rig.tag_id(&keep('1')).is_some() && rig.tag_id(&keep('2')).is_some());
}

#[test]
fn fetch_stages_a_candidate_and_never_moves_the_active_tag() {
    let rig = Rig::new();
    let r = rig.release();
    let tag = rig.active(&r);
    rig.seed(&r, &tag, '1', 60);
    rig.set_tag(&tag, '3');
    rig.queue("2");
    let (result, out) = rig.update(&r, true);
    result.unwrap();
    assert_eq!(rig.tag_id(&tag), Some(id('3')));
    assert_eq!(
        rig.tag_id(out["candidate"].as_str().unwrap()),
        Some(id('2'))
    );
    assert_eq!(rig.selection().unwrap().proof.image_id, id('1'));
}

/// How a check of a managed image runs out of time: core's own limit, the exercise's (with the step
/// it was in), and the opencode exercise's.
const OUT_OF_TIME: [Option<&str>; 3] = [
    None,
    Some("first turn timeout"),
    Some("hard timeout (47s budget)"),
];

/// Sets the rig up so that the next check, or every check, runs out of time the given way.
fn run_out_of_time(rig: &Rig, how: Option<&str>, once: bool) {
    match how {
        None => {
            fs::write(rig.s.join("stall"), "").unwrap();
            rig.flag("stall-once", once);
            CHECK_LIMIT.set(Some(Duration::from_secs(3)));
        }
        Some(reason) => fs::write(
            rig.s.join(if once { "once.json" } else { "probe.json" }),
            json!({"ok":false,"reason":reason}).to_string(),
        )
        .unwrap(),
    }
}

/// Clears [`CHECK_LIMIT`] when a test ends, also when it fails.
struct PlainLimit;
impl Drop for PlainLimit {
    fn drop(&mut self) {
        CHECK_LIMIT.set(None);
    }
}

fn exercises(rig: &Rig) -> usize {
    rig.calls().matches("--entrypoint=node").count()
}

/// (core#2315) A check that ran out of time is run once more, and only a pass admits the image: a
/// daily check, an explicit one and an update's.
#[test]
fn a_check_that_ran_out_of_time_is_run_once_more_2315() {
    let _plain = PlainLimit;
    for how in OUT_OF_TIME {
        for case in ["job", "explicit", "update"] {
            let rig = Rig::new();
            let r = rig.release();
            let tag = rig.active(&r);
            rig.seed(&r, &tag, '1', MAX_AGE + 60);
            run_out_of_time(&rig, how, true);
            match case {
                "job" => assert_eq!(rig.arm_note(&tag), None, "{how:?}"),
                "explicit" => drop(prove_image(&rig.rt, CLI, &tag, true).unwrap()),
                _ => rig.update(&r, false).0.unwrap(),
            }
            assert_eq!(exercises(&rig), 2, "{case} {how:?}");
            let saved: Proof = read(&receipt_path(CLI, &id('1')).unwrap()).unwrap();
            assert!(fresh(&saved, CLI, &id('1'), now()), "{case} {how:?}");
            CHECK_LIMIT.set(None);
        }
    }
}

/// (core#2315) Out of time twice: no third attempt, a result past its day never serves the job, and the
/// refusal says what to do. The next job checks again.
#[test]
fn a_check_that_ran_out_of_time_twice_refuses_and_says_what_to_do_2315() {
    let _plain = PlainLimit;
    for how in OUT_OF_TIME {
        let rig = Rig::new();
        let r = rig.release();
        let tag = rig.active(&r);
        rig.seed(&r, &tag, '1', MAX_AGE + 1);
        run_out_of_time(&rig, how, false);
        let (why, detail) = rig.arm(&tag).unwrap_err();
        assert_eq!(why, FloorUnarmed::SeatImageCheckFailed, "{how:?}");
        assert_eq!(exercises(&rig), 2, "{how:?}");
        assert!(
            detail.contains("ran out of time twice"),
            "{how:?}: {detail}"
        );
        assert!(detail.contains("busy"), "{detail}");
        assert!(detail.contains("seat-image check claude"), "{detail}");
        CHECK_LIMIT.set(None);
        rig.flag("stall", false);
        rig.probe();
        assert_eq!(rig.arm(&tag).unwrap().id, id('1'), "{how:?}");
    }
}

/// (core#2315) A check that failed, also one that failed and then hung or one that floods its output, is
/// not repeated: it deletes the result and refuses the job. So does a failure in the second attempt.
#[test]
fn a_failed_check_is_not_repeated_2315() {
    let _plain = PlainLimit;
    for case in [
        "fail-proof",
        "flood",
        "failed and hung",
        "late, then failed",
    ] {
        let rig = Rig::new();
        let r = rig.release();
        let tag = rig.active(&r);
        rig.seed(&r, &tag, '1', MAX_AGE + 60);
        let mut attempts = 1;
        match case {
            "failed and hung" => {
                fs::write(rig.s.join("stall"), r#"{"ok":false,"reason":"version"}"#).unwrap();
                // Long enough for the stand-in to answer first on a busy computer.
                CHECK_LIMIT.set(Some(Duration::from_secs(5)));
            }
            "late, then failed" => {
                run_out_of_time(&rig, Some("first turn timeout"), true);
                rig.flag("fail-proof", true);
                attempts = 2;
            }
            flag => rig.flag(flag, true),
        }
        let (why, detail) = rig.arm(&tag).unwrap_err();
        assert_eq!(why, FloorUnarmed::SeatImageCheckFailed, "{case}: {detail}");
        assert!(!detail.contains("ran out of time"), "{case}: {detail}");
        assert_eq!(exercises(&rig), attempts, "{case}");
        assert!(!receipt_path(CLI, &id('1')).unwrap().exists(), "{case}");
        CHECK_LIMIT.set(None);
    }
}

/// (core#2315) The operator's own image is used without a pass, so its check is not repeated.
#[test]
fn an_operator_image_whose_check_ran_out_of_time_is_checked_once_2315() {
    let rig = Rig::new();
    std::env::set_var("WICKED_SEAT_IMAGE_CLAUDE", "own:3");
    rig.set_tag("own:3", 'c');
    run_out_of_time(&rig, Some("first turn timeout"), false);
    let note = rig.arm_note("own:3").unwrap();
    assert!(note.contains("timed out"), "{note}");
    assert_eq!(exercises(&rig), 1);
}

/// An `opencode` stand-in for the exercise: `@MODE@` says what it does wrong; every `run` hangs.
const FAKE_OPENCODE: &str = r#"#!/usr/bin/env node
const mode = '@MODE@', [cmd, ...rest] = process.argv.slice(2);
const hang = () => setInterval(() => {}, 1000);
if (cmd === '--version') { if (mode === 'version hangs') hang(); else console.log('opencode v1.2.3'); }
else if (cmd === 'serve' && mode === 'serve exits') process.exit(3);
else if (cmd === 'serve' && mode !== 'serve hangs') require('http').createServer((q, r) => {
  const open = q.url === '/' || mode === 'open API';
  const want = 'Basic ' + Buffer.from('opencode:' + process.env.OPENCODE_PASSWORD).toString('base64');
  r.writeHead(open || q.headers.authorization === want ? 200 : 401).end('{}');
}).listen(Number(rest[rest.indexOf('--port') + 1]), '127.0.0.1');
else hang();
"#;

/// (core#2315) The opencode exercise names a required check that failed also when its time then ends, and
/// tells a step that only ran out of time apart from one that failed.
#[test]
fn the_opencode_exercise_tells_out_of_time_from_a_failed_check_2315() {
    if crate::test_sandbox::skip(
        crate::test_sandbox::Need::Loopback,
        "the_opencode_exercise_tells_out_of_time_from_a_failed_check_2315",
    ) {
        return;
    }
    // spawn-audit: test-only — the exercise's own interpreter.
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("skipped: no node on this computer");
        return;
    }
    let (hard, run) = ("HARD_MS = 47000", "RUN_MS = 15000");
    for (mode, limit, short, reason) in [
        // The failed security check wins over the whole exercise's limit and over a step's.
        ("open API", hard, "HARD_MS = 9000", "auth_negative_control"),
        ("open API", run, "RUN_MS = 500", "auth_negative_control"),
        ("run hangs", run, "RUN_MS = 500", "run_json_events timeout"),
        (
            "serve hangs",
            hard,
            "HARD_MS = 2000",
            "hard timeout (47s budget)",
        ),
        (
            "serve hangs",
            "READY_MS = 12000",
            "READY_MS = 1000",
            "serve_ready timeout",
        ),
        ("serve exits", run, run, "serve_ready"),
        (
            "version hangs",
            "killGroup(c); }, 8000)",
            "killGroup(c); }, 500)",
            "binary_found timeout",
        ),
    ] {
        let dir = super::super::RemoveOnDrop(
            std::env::temp_dir().join(format!("opencode-{}", uuid::Uuid::new_v4().simple())),
        );
        fs::create_dir_all(&dir.0).unwrap();
        crate::test_env::install_stub(
            &dir.0.join("opencode"),
            &FAKE_OPENCODE.replace("@MODE@", mode),
        );
        assert!(OPENCODE.contains(limit), "{limit}");
        let mut path = std::ffi::OsString::from(&dir.0);
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        // spawn-audit: test-only — the exercise as the container runs it, on a stand-in CLI.
        let mut c = Command::new("node");
        c.args(["-", "opencode"])
            .env("PATH", path)
            .env("HOME", &dir.0);
        let source = OPENCODE.replace(limit, short);
        let out = crate::k8s::run_capped(
            c,
            Some(source.as_bytes()),
            Duration::from_secs(60),
            MAX_RECEIPT,
        );
        let got: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            got,
            json!({"ok":false,"reason":reason}),
            "{mode} with {short}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
