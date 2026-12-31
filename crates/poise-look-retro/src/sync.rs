//! Keyed scene nodes: the look says what it wants each time, and only the differences reach the
//! scene graph. Nothing animates: every change jumps.

use std::collections::{HashMap, HashSet};

use poise_desktop::{ItemKey, Part, SpaceId};
use poise_math::{Mat4, Rect};
use poise_scene::{About, HitTag, SceneGraph, SceneNodeId, SceneNodeKind};
use poise_types::{OutputId, WindowId};

/// What a node stands for, stable from one frame to the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Key {
    Space(SpaceId),
    /// A window or a group, with its own view.
    Item(ItemKey),
    /// What a window's client draws.
    Client(WindowId),
    /// A window without the focus, darkened.
    Dim(WindowId),
    /// Everything that is drawn for one owner, and a piece of it in the order it is drawn.
    Canvas(Owner),
    Piece(Owner, u16),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Owner {
    /// The desktop of an output that has no wallpaper.
    Background(OutputId),
    /// The places that windows left, below the windows of a space.
    Wells(SpaceId),
    /// The frame of a window, or the titles of a group.
    Frame(ItemKey),
    /// Where a drag goes, the chosen container and what a resize tells, above a space's windows.
    Marks(SpaceId),
    Overview(OutputId),
    Menu,
}

/// What a press on a node means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tag {
    Part(ItemKey, Part),
    /// Decoration that the WM does not act on, such as the border of a tile.
    Inert(ItemKey),
    MenuEntry(u16),
    Menu,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Want {
    pub key: Key,
    /// `None`: the root.
    pub parent: Option<Key>,
    pub kind: SceneNodeKind,
    pub rect: Rect,
    pub transform: Mat4,
    pub opacity: f32,
    /// Nothing of the node or under it is drawn or hit outside this, in its own coordinates.
    pub clip_rect: Option<Rect>,
    pub tag: Option<Tag>,
    /// Its height among its siblings; without one, above those before it.
    pub z: Option<i32>,
    /// What it tells about, for shared pictures.
    pub about: Option<About>,
}

impl Tag {
    /// What the engine is told: whose frame it is. So nothing falls through to the window below.
    fn hit(self) -> HitTag {
        match self {
            Self::Part(ItemKey::Window(w), _) | Self::Inert(ItemKey::Window(w)) => {
                HitTag::Shell(poise_desktop::frame_tag(w))
            }
            Self::Part(ItemKey::Group(g), Part::Slot(slot)) => {
                HitTag::Shell(poise_desktop::slot_tag(g, slot))
            }
            // Of the menu, and of no window.
            _ => HitTag::Shell(0),
        }
    }
}

impl Want {
    pub fn new(key: Key, parent: Option<Key>, kind: SceneNodeKind, rect: Rect) -> Self {
        Self {
            key,
            parent,
            kind,
            rect,
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip_rect: None,
            tag: None,
            z: None,
            about: None,
        }
    }
}

#[derive(Debug, Clone)]
struct Held {
    id: SceneNodeId,
    parent: SceneNodeId,
    z: i32,
    want: Want,
}

#[derive(Debug, Default)]
pub(crate) struct Synced {
    held: HashMap<Key, Held>,
    tags: HashMap<SceneNodeId, Tag>,
    /// Changes written to the scene by the last [`Self::apply`].
    pub writes: u64,
}

impl Synced {
    /// Makes the scene hold exactly `wants`, which come parents first and bottom to top among
    /// siblings.
    pub fn apply(&mut self, scene: &mut SceneGraph, wants: Vec<Want>) {
        self.writes = 0;
        self.tags.clear();
        let mut seen: HashSet<Key> = HashSet::with_capacity(wants.len());
        let mut next_z: HashMap<Option<Key>, i32> = HashMap::new();
        for want in wants {
            let parent = match want.parent {
                None => scene.root,
                Some(key) => match self.held.get(&key) {
                    Some(held) => held.id,
                    None => continue,
                },
            };
            let z = want.z.unwrap_or_else(|| {
                let z = next_z.entry(want.parent).or_insert(0);
                *z += 1;
                *z
            });
            // The engine asks only whose frame it is. What it means is in `tags`.
            let hit = want.tag.map_or(HitTag::Auto, Tag::hit);
            let key = want.key;
            seen.insert(key);
            let id = match self.held.get_mut(&key) {
                Some(held) if held.parent == parent && scene.get(held.id).is_some() => {
                    if held.z != z || held.want != want {
                        if let Some(node) = scene.get_mut(held.id) {
                            node.kind = want.kind.clone();
                            node.local_rect = want.rect;
                            node.transform = want.transform;
                            node.opacity = want.opacity;
                            node.clip_rect = want.clip_rect;
                            node.z_index = z;
                            node.hit = hit;
                            node.about = want.about;
                        }
                        // `commit_damage_diff` finds what moved, in world space.
                        held.z = z;
                        held.want = want.clone();
                        self.writes += 1;
                    }
                    held.id
                }
                stale => {
                    // New, or under another parent now: removing a parent took its children too.
                    if let Some(held) = stale {
                        scene.remove_node(held.id);
                    }
                    let id = scene.add_node(parent, want.kind.clone(), want.rect);
                    if let Some(node) = scene.get_mut(id) {
                        node.transform = want.transform;
                        node.opacity = want.opacity;
                        node.clip_rect = want.clip_rect;
                        node.z_index = z;
                        node.hit = hit;
                        node.about = want.about;
                    }
                    self.writes += 1;
                    self.held.insert(
                        key,
                        Held {
                            id,
                            parent,
                            z,
                            want: want.clone(),
                        },
                    );
                    id
                }
            };
            if let Some(tag) = want.tag {
                self.tags.insert(id, tag);
            }
        }
        let gone: Vec<Key> = self
            .held
            .keys()
            .filter(|k| !seen.contains(k))
            .copied()
            .collect();
        for key in gone {
            if let Some(held) = self.held.remove(&key) {
                scene.remove_node(held.id);
                self.writes += 1;
            }
        }
    }

    pub fn tag(&self, id: SceneNodeId) -> Option<Tag> {
        self.tags.get(&id).copied()
    }

    /// The node that draws `window`'s surface.
    pub fn surface_node(&self, window: WindowId) -> Option<SceneNodeId> {
        self.held.get(&Key::Client(window)).map(|h| h.id)
    }

    /// Takes every node of the look out of the scene.
    pub fn clear(&mut self, scene: &mut SceneGraph) {
        for (_, held) in self.held.drain() {
            scene.remove_node(held.id);
        }
        self.tags.clear();
    }
}
