//! What a board says about the other machines that joined it. Every surface takes its words from
//! [`EnvPaint`], and a board of one machine gets none from it.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use uuid::Uuid;

use crate::domain::{EnvId, Present, TargetEnv};
use crate::placement::{Placement, LOCAL};
use crate::scope::parse_remote_project_key;
use crate::ui::display_width;

/// How the environments of a board are doing, as far as this session knows. Never in a store.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvLinks {
    /// The machines that are connected to the board's own. `None` while nobody can say: nothing
    /// reads as offline for it then.
    present: Option<Present>,
    /// Machines something was asked of in vain, until one of them answers again.
    unreachable: BTreeSet<EnvId>,
    /// What people call the board's own machine where the board is shown on another one.
    home: Option<String>,
}

impl EnvLinks {
    /// The board's own machine: `local`, or its name where that would be this one's.
    pub fn own(&self) -> &str {
        self.home.as_deref().unwrap_or(LOCAL)
    }

    pub fn offline(&self, env: &EnvId) -> bool {
        let away = self.present.as_ref().is_some_and(|there| there.lacks(env));
        away || self.unreachable.contains(env)
    }
}

/// [`EnvLinks`], shared by a board and its project preview.
#[derive(Debug, Clone, Default)]
pub(crate) struct SharedEnvLinks(Arc<Mutex<EnvLinks>>);

impl SharedEnvLinks {
    fn lock(&self) -> MutexGuard<'_, EnvLinks> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn now(&self) -> EnvLinks {
        self.lock().clone()
    }

    pub(crate) fn set_home(&self, name: &str) {
        self.lock().home = Some(name.to_string());
    }

    /// Take which machines are there, and whether that is news.
    pub(crate) fn set_present(&self, present: Option<Present>) -> bool {
        let mut links = self.lock();
        if links.present == present {
            return false;
        }
        // A machine that came back answers again. One that was there all along may still have
        // failed at something.
        let before = links.present.take().unwrap_or_default().machines;
        let came = present.iter().flat_map(|there| &there.machines);
        for env in came.filter(|env| !before.contains(env)) {
            links.unreachable.remove(env);
        }
        links.present = present;
        true
    }

    /// `env` answered, or did not, and whether that is news.
    pub(crate) fn reached(&self, env: &EnvId, reached: bool) -> bool {
        let mut links = self.lock();
        if reached {
            links.unreachable.remove(env)
        } else {
            links.unreachable.insert(env.clone())
        }
    }
}

/// What one frame says about machines.
#[derive(Debug, Clone, Default)]
pub struct EnvPaint<'a> {
    /// `None` on a board built without a store.
    pub placement: Option<&'a Placement>,
    pub links: EnvLinks,
    /// Where the project under an open picker's cursor is, for the idle status row, and the
    /// longest such text of its list.
    pub picked: Option<(String, String)>,
}

impl EnvPaint<'_> {
    fn placed(&self) -> Option<&Placement> {
        self.placement.filter(|placement| placement.any())
    }

    /// The board says something about machines at all.
    pub fn any(&self) -> bool {
        self.placed().is_some()
    }

    /// `vps`, or `vps offline`.
    pub fn label(&self, env: &EnvId) -> String {
        let name = self.placement.map_or(env.as_str(), |on| on.name(env));
        if self.links.offline(env) {
            format!("{name} offline")
        } else {
            name.to_string()
        }
    }

    /// Where a task runs: `local` on the board's own machine, `vps offline`, or `gpu or vps` while nothing says which.
    pub fn target(&self, target: &TargetEnv) -> String {
        match target {
            TargetEnv::Local => self.links.own().to_string(),
            TargetEnv::Remote(env) => self.label(env),
            TargetEnv::Ambiguous(on) => {
                let mut on: Vec<String> = on.iter().map(|env| self.label(env)).collect();
                on.sort_by_key(|label| label.to_lowercase());
                on.join(" or ")
            }
        }
    }

    /// `label` with where the task `id` is at its end, for one that is not on the board's own
    /// machine. Also where the board is looked at for one machine: its projects have tasks on
    /// others.
    pub(crate) fn on_row(&self, id: Uuid, label: String) -> String {
        let Some(target) = self.placed().and_then(|on| on.task_target(id)) else {
            return label;
        };
        // A bare `· vps` never reads as a last word of the title.
        let separator = if label.is_empty() { "· " } else { " · " };
        format!("{label}{separator}{}", self.target(target))
    }

    /// `2/3 connected`, on a board that knows other machines, while anybody can say.
    fn connected(&self) -> Option<String> {
        let linked = self.placed()?.linked();
        let present = self.links.present.as_ref()?;
        let present = present.complete.then_some(&present.machines)?;
        let up = linked.iter().filter(|env| present.contains(env)).count();
        (!linked.is_empty()).then(|| format!("{up}/{} connected", linked.len()))
    }

    /// `1/2 connected · gpu offline`: how the links are doing, for the idle status row. `None`
    /// while nothing is known.
    pub fn links_status(&self) -> Option<String> {
        const NAMED: usize = 3;
        let placement = self.placed()?;
        let mut away = placement.linked();
        away.retain(|env| self.links.offline(env));
        let offline = (!away.is_empty()).then(|| {
            let named = away.iter().take(NAMED).map(|env| placement.name(env));
            let more = match away.len().saturating_sub(NAMED) {
                0 => String::new(),
                more => format!(" +{more}"),
            };
            format!("{}{more} offline", named.collect::<Vec<_>>().join(", "))
        });
        let parts: Vec<String> = self.connected().into_iter().chain(offline).collect();
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    /// The machines the project at `path` is on, the board's own first.
    fn on(&self, path: &str) -> Option<Vec<String>> {
        let placement = self.placed()?;
        let Some(places) = placement.places(path) else {
            return Some(vec![self.links.own().to_string()]);
        };
        let local = places.local.iter().map(|_| self.links.own().to_string());
        let mut envs: Vec<&EnvId> = places.on.keys().collect();
        envs.sort_by_key(|env| placement.name(env).to_lowercase());
        Some(
            local
                .chain(envs.into_iter().map(|env| self.label(env)))
                .collect(),
        )
    }

    /// `local · vps`: the machines the project at `path` is on, as many as fit `width`, then how
    /// many are left out. `None` on a board of one machine.
    pub(crate) fn project_cell(&self, path: &str, width: usize) -> Option<String> {
        let on = self.on(path)?;
        let cell = |shown: usize| {
            let left = on.len() - shown;
            let mut parts = on[..shown].to_vec();
            if left > 0 {
                parts.push(format!("+{left}"));
            }
            parts.join(" · ")
        };
        let fits = |text: &String| display_width(text) <= width;
        (0..=on.len()).rev().map(cell).find(fits)
    }

    /// The project at `path` in full: `local: /w/app · vps: /srv/app` when it is on another
    /// machine, else the path as it is.
    pub fn project_path(&self, path: &str) -> String {
        let Some(places) = self.placement.and_then(|on| on.places(path)) else {
            // Never the key itself, also when nothing else is known of the project.
            return match parse_remote_project_key(path) {
                Some((env, there)) => format!("{}: {there}", self.label(&env)),
                None => path.to_string(),
            };
        };
        let own = self.links.own();
        let local = places.local.iter().map(|path| format!("{own}: {path}"));
        let mut on: Vec<_> = places.on.iter().collect();
        on.sort_by_key(|(env, _)| self.label(env).to_lowercase());
        let on = on
            .into_iter()
            .map(|(env, path)| format!("{}: {path}", self.label(env)));
        local.chain(on).collect::<Vec<_>>().join(" · ")
    }

    /// Whether `query`, in lowercase, names a machine the project at `path` is on.
    pub(crate) fn project_matches(&self, path: &str, query: &str) -> bool {
        let own = self.links.own().to_lowercase();
        self.placed()
            .is_some_and(|placement| match placement.places(path) {
                Some(places) => {
                    (places.local.is_some() && own.contains(query))
                        || places
                            .on
                            .keys()
                            .any(|env| placement.name(env).to_lowercase().contains(query))
                }
                None => own.contains(query),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::DomainState;

    fn env(id: &str) -> EnvId {
        EnvId::parse(id).expect("id")
    }

    fn paint(placement: &Placement, links: EnvLinks) -> EnvPaint<'_> {
        EnvPaint {
            placement: Some(placement),
            links,
            picked: None,
        }
    }

    #[test]
    fn only_what_is_known_to_be_away_is_offline() {
        let (vps, gpu) = (env("vps-1"), env("gpu-2"));
        let shared = SharedEnvLinks::default();
        let offline = || [&vps, &gpu].map(|env| shared.now().offline(env));
        assert_eq!(offline(), [false, false], "nobody can say, nothing failed");
        // Whoever answers for its own link only says nothing of the others.
        let own = Present {
            complete: false,
            ..Present::only([vps.clone()])
        };
        assert!(shared.set_present(Some(own)));
        assert_eq!(offline(), [false, false], "nobody said that gpu is away");
        let only_vps = || Some(Present::only([vps.clone()]));
        assert!(shared.set_present(only_vps()));
        assert!(!shared.set_present(only_vps()), "no news");
        assert_eq!(offline(), [false, true]);

        // It failed while it was there, until it answers.
        assert!(shared.reached(&vps, false));
        assert_eq!(offline(), [true, true]);
        shared.set_present(Some(Present::only([vps.clone(), gpu.clone()])));
        assert_eq!(offline(), [true, false], "it was there all along");
        assert!(shared.reached(&vps, true));
        assert_eq!(offline(), [false, false]);

        // Coming back is an answer too, and nobody being able to say is none.
        shared.reached(&vps, false);
        shared.set_present(None);
        assert_eq!(offline(), [true, false]);
        shared.set_present(only_vps());
        assert_eq!(offline(), [false, true]);
    }

    #[test]
    fn a_project_says_where_it_is_without_its_key() {
        let (vps, gpu) = (env("vps-1"), env("gpu-2"));
        let mut state = DomainState::new();
        state.register_environment(&vps, "vps").expect("env");
        state.register_environment(&gpu, "gpu").expect("env");
        for (id, path) in [(&vps, "/srv/app"), (&gpu, "/mnt/app")] {
            state.add_checkout("/w/app", Some(id), path).expect("path");
        }
        let key = state.add_neutral_project("Train").expect("project");
        let added = state.add_checkout(&key, Some(&gpu), "/srv/train");
        added.expect("checkout");
        let placement = Placement::of(&state);
        let shared = SharedEnvLinks::default();
        shared.reached(&gpu, false);
        let paint = paint(&placement, shared.now());

        let cell = |path, width| paint.project_cell(path, width).expect("cell");
        assert_eq!(cell("/w/app", 40), "local · gpu offline · vps");
        assert_eq!(cell("/w/app", 24), "local · gpu offline · +1");
        assert_eq!(cell("/w/app", 12), "local · +2");
        assert_eq!(cell("/w/other", 40), "local");
        assert_eq!(cell(&key, 40), "gpu offline");
        assert_eq!(
            paint.project_path("/w/app"),
            "local: /w/app · gpu offline: /mnt/app · vps: /srv/app"
        );
        assert_eq!(paint.project_path(&key), "gpu offline: /srv/train");
        assert_eq!(paint.project_path("/w/other"), "/w/other");
        assert!(paint.project_matches("/w/app", "vp") && !paint.project_matches(&key, "vp"));

        // Shown on another machine, where "local" would be that one.
        shared.set_home("Box");
        let paint = self::paint(&placement, shared.now());
        assert_eq!(
            paint.project_cell("/w/app", 40).as_deref(),
            Some("Box · gpu offline · vps")
        );
        assert!(paint.project_path("/w/app").starts_with("Box: /w/app"));
        assert!(paint.project_matches("/w/app", "bo") && !paint.project_matches("/w/app", "loc"));

        let one = Placement::default();
        let bare = EnvPaint {
            placement: Some(&one),
            ..EnvPaint::default()
        };
        assert_eq!(bare.project_cell("/w/app", 40), None);
        assert_eq!(bare.project_path("/w/app"), "/w/app");
        assert!(!bare.project_matches("/w/app", "local"));
        assert_eq!(bare.connected(), None);
    }

    #[test]
    fn the_count_shows_only_while_somebody_can_say() {
        let vps = env("vps-1");
        let mut state = DomainState::new();
        state.register_environment(&vps, "vps").expect("env");
        state
            .register_environment(&env("gpu-2"), "gpu")
            .expect("env");
        let placement = Placement::of(&state);
        let shared = SharedEnvLinks::default();
        assert_eq!(paint(&placement, shared.now()).connected(), None);
        // One that is no longer linked counts for nothing.
        let here = Present::only([vps, env("old-3")]);
        shared.set_present(Some(Present {
            complete: false,
            ..here.clone()
        }));
        let some = paint(&placement, shared.now()).links_status();
        assert_eq!(some, None, "there may be more");
        shared.set_present(Some(here));
        let said = paint(&placement, shared.now());
        assert_eq!(said.connected().as_deref(), Some("1/2 connected"));
        let status = said.links_status();
        assert_eq!(status.as_deref(), Some("1/2 connected · gpu offline"));

        // While nobody can say, only what failed is known.
        shared.set_present(None);
        assert_eq!(paint(&placement, shared.now()).links_status(), None);
        shared.reached(&env("gpu-2"), false);
        let status = paint(&placement, shared.now()).links_status();
        assert_eq!(status.as_deref(), Some("gpu offline"));

        for name in ["one", "two", "zed"] {
            let id = env(&format!("{name}-9"));
            state.register_environment(&id, name).expect("env");
            shared.reached(&id, false);
        }
        let placement = Placement::of(&state);
        let status = paint(&placement, shared.now()).links_status();
        assert_eq!(status.as_deref(), Some("gpu, one, two +1 offline"));
    }
}
