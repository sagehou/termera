// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;

#[cfg(any(feature = "shell", feature = "terminal", test))]
use termera_core::domain::Capability;
use termera_core::domain::{Error, Owner, Session, SessionId};

const MAX_SESSIONS: usize = 32;
const MAX_PANES: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SplitDirection {
    Right,
    Below,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Pane {
    pub id: u32,
    pub session: SessionId,
    pub broadcast: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanePlacement {
    pub pane: Pane,
    pub bounds: [f32; 4],
    pub active: bool,
}

enum Layout {
    Pane(Pane),
    Split(SplitDirection, Box<Layout>, Box<Layout>),
}

impl Layout {
    fn panes(&self) -> usize {
        match self {
            Self::Pane(_) => 1,
            Self::Split(_, first, second) => first.panes() + second.panes(),
        }
    }

    fn first(&self) -> Pane {
        match self {
            Self::Pane(pane) => *pane,
            Self::Split(_, first, _) => first.first(),
        }
    }

    fn contains(&self, id: u32) -> bool {
        match self {
            Self::Pane(pane) => pane.id == id,
            Self::Split(_, first, second) => first.contains(id) || second.contains(id),
        }
    }

    #[cfg(any(feature = "shell", feature = "terminal", test))]
    fn pane_mut(&mut self, id: u32) -> Option<&mut Pane> {
        match self {
            Self::Pane(pane) => (pane.id == id).then_some(pane),
            Self::Split(_, first, second) => first.pane_mut(id).or_else(|| second.pane_mut(id)),
        }
    }

    fn attached(&self, session: SessionId) -> usize {
        match self {
            Self::Pane(pane) => usize::from(pane.session == session),
            Self::Split(_, first, second) => first.attached(session) + second.attached(session),
        }
    }

    fn find_session(&self, session: SessionId) -> Option<u32> {
        match self {
            Self::Pane(pane) => (pane.session == session).then_some(pane.id),
            Self::Split(_, first, second) => first
                .find_session(session)
                .or_else(|| second.find_session(session)),
        }
    }

    fn split(&mut self, selected: u32, direction: SplitDirection, new: Pane) -> bool {
        match self {
            Self::Pane(pane) if pane.id == selected => {
                *self = Self::Split(
                    direction,
                    Box::new(Self::Pane(*pane)),
                    Box::new(Self::Pane(new)),
                );
                true
            }
            Self::Pane(_) => false,
            Self::Split(_, first, second) => {
                first.split(selected, direction, new) || second.split(selected, direction, new)
            }
        }
    }

    fn retain(self, keep: &impl Fn(Pane) -> bool) -> Option<Self> {
        match self {
            Self::Pane(pane) => keep(pane).then_some(Self::Pane(pane)),
            Self::Split(direction, first, second) => {
                match (first.retain(keep), second.retain(keep)) {
                    (Some(first), Some(second)) => {
                        Some(Self::Split(direction, Box::new(first), Box::new(second)))
                    }
                    (Some(remaining), None) | (None, Some(remaining)) => Some(remaining),
                    (None, None) => None,
                }
            }
        }
    }

    fn position(&self, bounds: [f32; 4], active: u32, output: &mut Vec<PanePlacement>) {
        let [x, y, width, height] = bounds;
        match self {
            Self::Pane(pane) => output.push(PanePlacement {
                pane: *pane,
                bounds,
                active: pane.id == active,
            }),
            Self::Split(SplitDirection::Right, first, second) => {
                let half = width / 2.0;
                first.position([x, y, half, height], active, output);
                second.position([x + half, y, half, height], active, output);
            }
            Self::Split(SplitDirection::Below, first, second) => {
                let half = height / 2.0;
                first.position([x, y, width, half], active, output);
                second.position([x, y + half, width, half], active, output);
            }
        }
    }
}

struct Tab {
    layout: Layout,
    active: u32,
}

pub struct Workspace {
    owner: Owner,
    sessions: BTreeMap<SessionId, Session>,
    ordinals: BTreeMap<SessionId, u32>,
    tabs: Vec<Tab>,
    selected: Option<usize>,
    last_pane: u32,
}

impl Workspace {
    pub fn new(owner: Owner) -> Self {
        Self {
            owner,
            sessions: BTreeMap::new(),
            ordinals: BTreeMap::new(),
            tabs: Vec::new(),
            selected: None,
            last_pane: 0,
        }
    }

    pub fn tabs(&self) -> impl Iterator<Item = SessionId> + '_ {
        self.tabs.iter().map(|tab| tab.layout.first().session)
    }

    pub const fn selected_tab(&self) -> Option<usize> {
        self.selected
    }

    pub fn sessions(&self) -> impl Iterator<Item = (&Session, usize)> {
        self.sessions.values().map(|session| {
            let views = self
                .tabs
                .iter()
                .map(|tab| tab.layout.attached(session.id))
                .sum();
            (session, views)
        })
    }

    /// A presentation label local to one connection, never a routing key.
    /// Kept across detach and reattach; ending a sibling never renumbers it.
    pub fn session_ordinal(&self, id: SessionId) -> Option<u32> {
        self.ordinals.get(&id).copied()
    }

    #[cfg(feature = "shell")]
    pub(super) fn session(&self, id: SessionId) -> Option<&Session> {
        self.sessions.get(&id)
    }

    pub fn select_tab(&mut self, index: usize) -> Result<(), Error> {
        if index >= self.tabs.len() {
            return Err(Error::NotFound);
        }
        self.selected = Some(index);
        Ok(())
    }

    pub fn select_pane(&mut self, pane_id: u32) -> Result<(), Error> {
        let tab = self
            .selected
            .and_then(|index| self.tabs.get_mut(index))
            .ok_or(Error::NotFound)?;
        if !tab.layout.contains(pane_id) {
            return Err(Error::NotFound);
        }
        tab.active = pane_id;
        Ok(())
    }

    pub fn open_session(
        &mut self,
        session: Session,
        split: Option<SplitDirection>,
    ) -> Result<(), Error> {
        if session.owner != self.owner {
            return Err(Error::NotFound);
        }
        if self.sessions.contains_key(&session.id) {
            return Err(Error::Conflict);
        }
        if self.sessions.len() >= MAX_SESSIONS {
            return Err(Error::ResourceExhausted);
        }
        let ordinal = (1..=MAX_SESSIONS as u32)
            .find(|candidate| {
                !self.sessions.values().any(|other| {
                    other.connection_id == session.connection_id
                        && self.ordinals.get(&other.id) == Some(candidate)
                })
            })
            .ok_or(Error::ResourceExhausted)?;
        self.attach(session.id, split)?;
        self.ordinals.insert(session.id, ordinal);
        self.sessions.insert(session.id, session);
        Ok(())
    }

    #[cfg(any(feature = "shell", test))]
    pub(super) fn replace_terminal(
        &mut self,
        (pane_id, old): (u32, SessionId),
        fresh: Session,
    ) -> Result<(), Error> {
        let previous = self.sessions.get(&old).ok_or(Error::NotFound)?;
        if fresh.owner != self.owner || previous.connection_id != fresh.connection_id {
            return Err(Error::NotFound);
        }
        if self.sessions.contains_key(&fresh.id)
            || previous.capability != Capability::Terminal
            || fresh.capability != Capability::Terminal
        {
            return Err(Error::Conflict);
        }
        let ordinal = self.session_ordinal(old).ok_or(Error::Internal)?;
        let id = self
            .last_pane
            .checked_add(1)
            .ok_or(Error::ResourceExhausted)?;
        let tab = self
            .selected
            .and_then(|i| self.tabs.get_mut(i))
            .ok_or(Error::NotFound)?;
        let target = tab
            .layout
            .pane_mut(pane_id)
            .filter(|pane| pane.session == old)
            .ok_or(Error::NotFound)?;
        // Fresh identity fences delayed key, resize and broadcast callbacks.
        *target = Pane {
            id,
            session: fresh.id,
            broadcast: false,
        };
        tab.active = id;
        self.last_pane = id;
        self.sessions.remove(&old);
        self.sessions.insert(fresh.id, fresh);
        self.ordinals.remove(&old);
        self.ordinals.insert(fresh.id, ordinal);
        Ok(())
    }

    pub fn reattach(&mut self, session: SessionId) -> Result<(), Error> {
        if !self.sessions.contains_key(&session) {
            return Err(Error::NotFound);
        }
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            if let Some(id) = tab.layout.find_session(session) {
                tab.active = id;
                self.selected = Some(index);
                return Ok(());
            }
        }
        self.attach(session, None)
    }

    fn attach(&mut self, session: SessionId, split: Option<SplitDirection>) -> Result<(), Error> {
        if self
            .tabs
            .iter()
            .map(|tab| tab.layout.panes())
            .sum::<usize>()
            >= MAX_PANES
        {
            return Err(Error::ResourceExhausted);
        }
        let id = self
            .last_pane
            .checked_add(1)
            .ok_or(Error::ResourceExhausted)?;
        let pane = Pane {
            id,
            session,
            broadcast: false,
        };
        if let Some(direction) = split {
            let tab = self
                .selected
                .and_then(|index| self.tabs.get_mut(index))
                .ok_or(Error::NotFound)?;
            if !tab.layout.split(tab.active, direction, pane) {
                return Err(Error::Internal);
            }
            tab.active = pane.id;
        } else {
            self.tabs.push(Tab {
                layout: Layout::Pane(pane),
                active: pane.id,
            });
            self.selected = Some(self.tabs.len() - 1);
        }
        self.last_pane = id;
        Ok(())
    }

    pub fn pane_layout(&self, compact: bool) -> Vec<PanePlacement> {
        let Some(tab) = self.selected.and_then(|index| self.tabs.get(index)) else {
            return Vec::new();
        };
        let mut result = Vec::new();
        tab.layout
            .position([0.0, 0.0, 1.0, 1.0], tab.active, &mut result);
        if compact {
            result.retain(|placement| placement.active);
            for placement in &mut result {
                placement.bounds = [0.0, 0.0, 1.0, 1.0];
            }
        }
        result
    }

    #[cfg(any(feature = "terminal", test))]
    pub fn is_terminal(&self, id: SessionId) -> bool {
        self.sessions
            .get(&id)
            .is_some_and(|session| session.capability == Capability::Terminal)
    }

    #[cfg(any(feature = "terminal", test))]
    pub fn set_broadcast(&mut self, id: u32, enabled: bool) -> Result<(), Error> {
        let pane = self
            .selected
            .and_then(|index| self.tabs.get_mut(index))
            .and_then(|tab| tab.layout.pane_mut(id))
            .ok_or(Error::NotFound)?;
        if !self
            .sessions
            .get(&pane.session)
            .is_some_and(|session| session.capability == Capability::Terminal)
        {
            return Err(Error::Unsupported);
        }
        pane.broadcast = enabled;
        Ok(())
    }

    #[cfg(any(feature = "terminal", test))]
    pub fn broadcast_targets(&self, pane: u32, compact: bool) -> Vec<SessionId> {
        if compact {
            return Vec::new();
        }
        let panes = self.pane_layout(false);
        if !panes
            .iter()
            .any(|item| item.active && item.pane.broadcast && item.pane.id == pane)
        {
            return Vec::new();
        }
        panes
            .into_iter()
            .filter(|target| target.pane.broadcast && target.pane.id != pane)
            .map(|target| target.pane.session)
            .collect()
    }

    pub fn close_pane(&mut self, pane_id: u32) -> Result<(), Error> {
        let index = self.selected.ok_or(Error::NotFound)?;
        if !self.tabs[index].layout.contains(pane_id) {
            return Err(Error::NotFound);
        }
        let tab = self.tabs.remove(index);
        if let Some(layout) = tab.layout.retain(&|pane| pane.id != pane_id) {
            let active = if layout.contains(tab.active) {
                tab.active
            } else {
                layout.first().id
            };
            self.tabs.insert(index, Tab { layout, active });
        }
        self.select_adjacent(index);
        Ok(())
    }

    pub fn close_tab(&mut self) -> Result<(), Error> {
        let index = self.selected.ok_or(Error::NotFound)?;
        self.tabs.remove(index);
        self.select_adjacent(index);
        Ok(())
    }

    pub fn end_session(&mut self, session: SessionId) -> Result<(), Error> {
        self.sessions.remove(&session).ok_or(Error::NotFound)?;
        self.ordinals.remove(&session);
        let previous = self.selected.unwrap_or(0);
        let mut adjacent = 0;
        let mut remaining = Vec::new();
        for (index, tab) in self.tabs.drain(..).enumerate() {
            if index == previous {
                adjacent = remaining.len();
            }
            if let Some(layout) = tab.layout.retain(&|pane| pane.session != session) {
                let active = if layout.contains(tab.active) {
                    tab.active
                } else {
                    layout.first().id
                };
                remaining.push(Tab { layout, active });
            }
        }
        self.tabs = remaining;
        self.select_adjacent(adjacent);
        Ok(())
    }

    fn select_adjacent(&mut self, index: usize) {
        self.selected = self.tabs.len().checked_sub(1).map(|last| index.min(last));
    }
}

#[cfg(test)]
mod tests {
    use termera_core::domain::{Capability, ConnectionId, SessionState, TenantId, UserId};

    use super::*;

    fn owner(user: u128) -> Owner {
        Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(user).unwrap(),
        }
    }

    fn session(id: u128) -> Session {
        Session {
            id: SessionId::new(id).unwrap(),
            owner: owner(1),
            connection_id: ConnectionId::new(id).unwrap(),
            capability: Capability::Terminal,
            state: SessionState::Active,
        }
    }

    #[test]
    fn retry_replaces_only_the_intended_split_at_capacity_and_fences_old_input() {
        let first = session(1);
        let mut workspace = Workspace::new(first.owner);
        workspace.open_session(first, None).unwrap();
        let same = |id| Session {
            connection_id: first.connection_id,
            ..session(id)
        };
        workspace
            .open_session(same(2), Some(SplitDirection::Right))
            .unwrap();
        workspace.set_broadcast(1, true).unwrap();
        workspace.set_broadcast(2, true).unwrap();
        for id in 3..=MAX_SESSIONS as u128 {
            workspace.open_session(session(id), None).unwrap();
        }
        let target = (1, first.id);
        let fresh = same(100);
        assert_eq!(
            workspace.replace_terminal(target, fresh),
            Err(Error::NotFound)
        );
        workspace.select_tab(0).unwrap();
        let initial = workspace.pane_layout(false);
        for rejected in [
            session(100),
            Session {
                owner: owner(2),
                ..fresh
            },
            same(2),
        ] {
            assert!(workspace.replace_terminal(target, rejected).is_err());
            assert_eq!(workspace.pane_layout(false), initial);
        }
        workspace.replace_terminal(target, fresh).unwrap();
        let panes = workspace.pane_layout(false);
        assert_eq!(panes[0].bounds, initial[0].bounds);
        assert_eq!(panes[1].pane, initial[1].pane);
        assert_eq!(panes[0].pane.session, fresh.id);
        assert!(panes[0].active && !panes[0].pane.broadcast);
        assert_eq!(workspace.session_ordinal(fresh.id), Some(1));
        assert_eq!(workspace.session_ordinal(same(2).id), Some(2));
        assert_eq!(workspace.sessions().count(), MAX_SESSIONS);
        assert_eq!(workspace.select_pane(1), Err(Error::NotFound));
        assert_eq!(workspace.reattach(first.id), Err(Error::NotFound));
        assert_eq!(
            workspace.replace_terminal(target, same(101)),
            Err(Error::NotFound)
        );
    }

    #[test]
    fn ordinals_distinguish_same_host_and_do_not_shift_on_close() {
        let first = session(1);
        let second = Session {
            connection_id: first.connection_id,
            ..session(2)
        };
        let other = session(3);
        let mut workspace = Workspace::new(first.owner);
        workspace.open_session(first, None).unwrap();
        workspace.close_tab().unwrap();
        workspace.open_session(second, None).unwrap();
        workspace.open_session(other, None).unwrap();
        workspace.reattach(first.id).unwrap();
        assert_eq!(workspace.session_ordinal(first.id), Some(1));
        assert_eq!(workspace.session_ordinal(second.id), Some(2));
        assert_eq!(workspace.session_ordinal(other.id), Some(1));
        workspace.end_session(first.id).unwrap();
        assert_eq!(workspace.session_ordinal(first.id), None);
        assert_eq!(workspace.session_ordinal(second.id), Some(2));
    }

    #[test]
    fn replacing_views_preserves_sessions_until_explicit_end() {
        let first = session(1);
        let mut workspace = Workspace::new(first.owner);
        workspace.open_session(first, None).unwrap();
        workspace.open_session(session(2), None).unwrap();
        workspace.reattach(first.id).unwrap();
        assert_eq!(workspace.selected_tab(), Some(0));
        assert_eq!(workspace.tabs().count(), 2);
        workspace.close_tab().unwrap();
        assert_eq!(workspace.sessions().next().unwrap().1, 0);
        workspace.close_tab().unwrap();
        assert_eq!(workspace.selected_tab(), None);
        assert_eq!(workspace.sessions().next().unwrap().1, 0);
        workspace.reattach(first.id).unwrap();
        workspace.end_session(first.id).unwrap();
        assert_eq!(workspace.tabs().count(), 0);
        assert_eq!(workspace.reattach(first.id), Err(Error::NotFound));
    }

    #[test]
    fn broadcast_reaches_only_opted_in_terminal_panes_on_the_current_tab() {
        let [first, second, third, external] = [session(1), session(2), session(3), session(4)];
        let mut workspace = Workspace::new(first.owner);
        workspace.open_session(first, None).unwrap();
        workspace
            .open_session(second, Some(SplitDirection::Right))
            .unwrap();
        workspace
            .open_session(third, Some(SplitDirection::Below))
            .unwrap();
        assert!(workspace.is_terminal(first.id));
        workspace.set_broadcast(1, true).unwrap();
        workspace.set_broadcast(3, true).unwrap();
        assert_eq!(workspace.broadcast_targets(3, false), [first.id]);
        assert!(workspace.broadcast_targets(1, false).is_empty());
        assert!(workspace.broadcast_targets(3, true).is_empty());
        workspace.open_session(external, None).unwrap();
        workspace.set_broadcast(4, true).unwrap();
        assert!(workspace.broadcast_targets(3, false).is_empty());
        assert!(workspace.broadcast_targets(4, false).is_empty());
        workspace.select_tab(0).unwrap();
        workspace.close_pane(1).unwrap();
        assert!(workspace.broadcast_targets(3, false).is_empty());
    }

    #[test]
    fn nested_splits_collapse_and_compact_layout_keeps_the_active_pane() {
        let [first, second, third] = [session(1), session(2), session(3)];
        let mut workspace = Workspace::new(first.owner);
        workspace.open_session(first, None).unwrap();
        workspace
            .open_session(second, Some(SplitDirection::Right))
            .unwrap();
        workspace
            .open_session(third, Some(SplitDirection::Below))
            .unwrap();
        let wide = workspace.pane_layout(false);
        assert_eq!(
            wide.iter().map(|pane| pane.bounds).collect::<Vec<_>>(),
            [
                [0.0, 0.0, 0.5, 1.0],
                [0.5, 0.0, 0.5, 0.5],
                [0.5, 0.5, 0.5, 0.5]
            ]
        );
        let compact = workspace.pane_layout(true);
        assert_eq!(compact[0].pane, wide[2].pane);
        assert_eq!(compact[0].bounds, [0.0, 0.0, 1.0, 1.0]);

        workspace.select_pane(wide[0].pane.id).unwrap();
        workspace.close_pane(wide[2].pane.id).unwrap();
        let wide = workspace.pane_layout(false);
        assert_eq!(wide.len(), 2);
        assert!(wide[0].active);
        assert_eq!(wide[1].bounds, [0.5, 0.0, 0.5, 1.0]);
        assert_eq!(
            workspace
                .sessions()
                .find(|(s, _)| s.id == third.id)
                .unwrap()
                .1,
            0
        );
    }

    #[test]
    fn foreign_or_duplicate_session_cannot_change_a_workspace() {
        let first = session(1);
        let mut workspace = Workspace::new(first.owner);
        let foreign = Session {
            owner: owner(2),
            ..first
        };
        assert_eq!(workspace.open_session(foreign, None), Err(Error::NotFound));
        assert_eq!(
            workspace.open_session(first, Some(SplitDirection::Below)),
            Err(Error::NotFound)
        );
        assert_eq!(workspace.sessions().count(), 0);
        workspace.open_session(first, None).unwrap();
        assert_eq!(workspace.open_session(first, None), Err(Error::Conflict));
        assert_eq!(workspace.tabs().count(), 1);
    }
}
