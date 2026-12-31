use std::cell::OnceCell;

use bumpalo::Bump;

use crate::{pos::Pos, symbol::Symbol, value::Slot};

const MAX_LAYERS: usize = 8;
const SMALL: usize = 16;

#[derive(Clone, Copy)]
pub struct Attr<'a> {
    pub name: Symbol,
    pub pos: Pos,
    pub value: Slot<'a>,
}

pub struct Attrs<'a> {
    top: &'a [Attr<'a>],
    below: Option<&'a Below<'a>>,
}

struct Below<'a> {
    layers: &'a [&'a [Attr<'a>]],
    flat: OnceCell<&'a [Attr<'a>]>,
}

fn find<'a>(layer: &'a [Attr<'a>], name: Symbol) -> Option<&'a Attr<'a>> {
    layer
        .binary_search_by_key(&name, |attr| attr.name)
        .ok()
        .and_then(|index| layer.get(index))
}

impl<'a> Attrs<'a> {
    pub fn new(arena: &'a Bump, mut attrs: Vec<Attr<'a>>) -> &'a Self {
        attrs.sort_unstable_by_key(|attr| attr.name);
        Self::from_sorted(arena, arena.alloc_slice_copy(&attrs))
    }

    pub fn from_sorted(arena: &'a Bump, attrs: &'a [Attr<'a>]) -> &'a Self {
        arena.alloc(Self {
            top: attrs,
            below: None,
        })
    }

    pub fn get(&self, name: Symbol) -> Option<&'a Attr<'a>> {
        find(self.top, name).or_else(|| {
            self.below?
                .layers
                .iter()
                .find_map(|layer| find(layer, name))
        })
    }

    pub fn value(&self, name: Symbol) -> Option<Slot<'a>> {
        self.get(name).map(|attr| attr.value)
    }

    pub fn update(&'a self, arena: &'a Bump, over: &'a Self) -> &'a Self {
        if over.is_empty() {
            return self;
        }
        if self.is_empty() {
            return over;
        }
        let top = over.all(arena);
        let below = self.below.map_or(&[][..], |below| below.layers);
        let size = self.top.len() + below.iter().map(|layer| layer.len()).sum::<usize>();
        if below.len() + 1 >= MAX_LAYERS || size < SMALL.max(top.len() * 4) {
            return Self::from_sorted(arena, merge(arena, top, self.all(arena)));
        }
        let layers = [&[self.top], below].concat();
        arena.alloc(Self {
            top,
            below: Some(arena.alloc(Below {
                layers: arena.alloc_slice_copy(&layers),
                flat: OnceCell::new(),
            })),
        })
    }

    pub fn is_empty(&self) -> bool {
        self.top.is_empty()
    }

    pub fn all(&self, arena: &'a Bump) -> &'a [Attr<'a>] {
        let Some(below) = self.below else {
            return self.top;
        };
        below.flat.get_or_init(|| {
            below
                .layers
                .iter()
                .fold(self.top, |over, under| merge(arena, over, under))
        })
    }
}

fn merge<'a>(arena: &'a Bump, over: &'a [Attr<'a>], under: &'a [Attr<'a>]) -> &'a [Attr<'a>] {
    let mut merged = bumpalo::collections::Vec::with_capacity_in(over.len() + under.len(), arena);
    let (mut over, mut under) = (over, under);
    while let ([first, over_rest @ ..], [second, under_rest @ ..]) = (over, under) {
        if first.name <= second.name {
            merged.push(*first);
            if first.name == second.name {
                under = under_rest;
            }
            over = over_rest;
        } else {
            merged.push(*second);
            under = under_rest;
        }
    }
    merged.extend_from_slice_copy(over);
    merged.extend_from_slice_copy(under);
    merged.into_bump_slice()
}
