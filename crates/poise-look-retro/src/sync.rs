//! Keyed scene nodes: the look says what it wants each time, and only the differences reach the
//! scene graph. Nothing animates: every change jumps.

use std::collections::{HashMap, HashSet};

use poise_desktop::{ItemKey, Part, SpaceId};
use poise_math::{Mat4, Rect};
use poise_scene::{HitTag, SceneGraph, SceneNodeId, SceneNodeKind};
use poise_types::{OutputId, WindowId};

/// What a node stands for, stable from one frame to the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Key {
    Background(OutputId),
    Space(SpaceId),
    Item(ItemKey),
    /// A piece of an item, numbered in the order it is drawn.
    Piece(ItemKey, u16),
    /// A line of the outline of `Desktop.previews[i]`, numbered.
    Preview(u16, u16),
    /// A piece of what stands below a picture, or below the empty last place, numbered.
    Label(OutputId, Option<SpaceId>, u16),
    /// A line around the empty last place of an overview, of the plus in it, or around a picture
    /// without windows, numbered.
    NewPlace(OutputId, u16),
    /// A piece of the field with what was typed in an overview, numbered.
    Search(OutputId, u16),
    /// A line around the picked one in the overview, numbered.
    Mark(OutputId, u16),
    Menu(u16),
}

/// What a press on a node means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tag {
    Part(ItemKey, Part),
    /// Decoration that the WM does not act on, such as the border of a tile.
    Inert(ItemKey),
    Client(WindowId),
    Desktop(OutputId),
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
}

impl Tag {
    /// What the input layer says is here, so that nothing falls through to the window below.
    fn hit(self) -> HitTag {
        match self {
            Self::Part(ItemKey::Window(w), _) | Self::Inert(ItemKey::Window(w)) => {
                HitTag::Shell(poise_desktop::frame_tag(w))
            }
            Self::Client(_) | Self::Desktop(_) => HitTag::Auto,
            // Of a group or of the menu, and of no window.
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
            let z = {
                let z = next_z.entry(want.parent).or_insert(0);
                *z += 1;
                *z
            };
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
            let hit = want.tag.map_or(HitTag::Auto, Tag::hit);
            if scene.get(id).is_some_and(|n| n.hit != hit)
                && let Some(node) = scene.get_mut(id)
            {
                node.hit = hit;
            }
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
        self.held.values().find_map(|h| match h.want.kind {
            SceneNodeKind::SurfaceInstance {
                window: Some(w), ..
            } if w == window => Some(h.id),
            _ => None,
        })
    }

    /// Takes every node of the look out of the scene.
    pub fn clear(&mut self, scene: &mut SceneGraph) {
        for (_, held) in self.held.drain() {
            scene.remove_node(held.id);
        }
        self.tags.clear();
    }
}
