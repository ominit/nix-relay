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
    layers: &'a [&'a [Attr<'a>]],
    flat: OnceCell<&'a [Attr<'a>]>,
}

impl<'a> Attrs<'a> {
    pub fn new(arena: &'a Bump, mut attrs: Vec<Attr<'a>>) -> &'a Self {
        attrs.sort_unstable_by_key(|attr| attr.name);
        Self::from_sorted(arena, arena.alloc_slice_copy(&attrs))
    }

    pub fn from_sorted(arena: &'a Bump, attrs: &'a [Attr<'a>]) -> &'a Self {
        arena.alloc(Self {
            layers: arena.alloc_slice_copy(&[attrs]),
            flat: OnceCell::from(attrs),
        })
    }

    pub fn get(&self, name: Symbol) -> Option<&'a Attr<'a>> {
        self.layers.iter().find_map(|layer| {
            layer
                .binary_search_by_key(&name, |attr| attr.name)
                .ok()
                .and_then(|index| layer.get(index))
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
        if self.layers.len() >= MAX_LAYERS || self.upper_bound() < SMALL.max(top.len() * 4) {
            return Self::from_sorted(arena, merge(arena, top, self.all(arena)));
        }
        let layers = [&[top], self.layers].concat();
        let layers = arena.alloc_slice_copy(&layers);
        arena.alloc(Self {
            layers,
            flat: OnceCell::new(),
        })
    }

    fn upper_bound(&self) -> usize {
        self.layers.iter().map(|layer| layer.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.layers.iter().all(|layer| layer.is_empty())
    }

    pub fn all(&self, arena: &'a Bump) -> &'a [Attr<'a>] {
        self.flat.get_or_init(|| {
            self.layers
                .iter()
                .copied()
                .reduce(|over, under| merge(arena, over, under))
                .unwrap_or_default()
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
