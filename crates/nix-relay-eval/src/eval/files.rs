use super::{Contexts, Error, Eval, Pos, Result, Slot, Value};
use crate::{
    path,
    pos::{Origin, Source},
    symbol::Symbol,
    syntax,
    value::Env,
};

impl<'a> Eval<'a> {
    pub fn eval_text(&self, text: &[u8], base: &[u8]) -> Result<Value<'a>> {
        self.force(self.parse_text(text, base)?)
    }

    pub fn parse_text(&self, text: &[u8], base: &[u8]) -> Result<Slot<'a>> {
        let source = self
            .sources
            .add(Origin::Text, self.arena.alloc_slice_copy(text));
        self.parse_source(source, base, None)
    }

    pub fn eval_file(&self, file: &[u8], pos: Pos) -> Result<Value<'a>> {
        let resolved = self.resolve_file(file, pos)?;
        let cached = self.files.borrow().get(&resolved).copied();
        if let Some(slot) = cached {
            return self.force(slot);
        }
        let slot = self.parse_file_with(&resolved, pos, None)?;
        self.files.borrow_mut().insert(resolved, slot);
        self.force_at(slot, pos)
    }

    pub fn eval_file_scoped(
        &self,
        file: &[u8],
        scope: Vec<(Symbol, Slot<'a>)>,
        pos: Pos,
    ) -> Result<Value<'a>> {
        let resolved = self.resolve_file(file, pos)?;
        self.force_at(self.parse_file_with(&resolved, pos, Some(scope))?, pos)
    }

    fn parse_file_with(
        &self,
        file: &[u8],
        pos: Pos,
        scope: Option<Vec<(Symbol, Slot<'a>)>>,
    ) -> Result<Slot<'a>> {
        let text = self.store.read_file(self, file, pos)?;
        let source = self.sources.add(
            Origin::File(self.arena.alloc_slice_copy(file)),
            self.arena.alloc_slice_copy(&text),
        );
        self.parse_source(source, path::parent(file), scope)
    }

    fn parse_source(
        &self,
        source: Source<'a>,
        base: &[u8],
        scope: Option<Vec<(Symbol, Slot<'a>)>>,
    ) -> Result<Slot<'a>> {
        let options = syntax::Options {
            base,
            home: self.settings.home.as_deref(),
            pipe_operators: self.settings.pipe_operators,
        };
        let ast = syntax::parse(source, &self.symbols, &self.known, &self.sources, &options)?;
        let mut binder = self.binder();
        let mut env: &'a Env<'a> = self.alloc_env(None, 0);
        if let Some(scope) = scope {
            binder = binder.with_scope(scope.iter().map(|(name, _)| *name));
            env = self.alloc_env(Some(env), scope.len());
            for (index, (_, slot)) in scope.into_iter().enumerate() {
                env.set(index, slot);
            }
        }
        let expr = binder.bind(ast)?;
        Ok(self.delay(self.arena.alloc(expr), env))
    }

    pub fn import_path(&self, slot: Slot<'a>, pos: Pos) -> Result<Vec<u8>> {
        let mut contexts = Contexts::new();
        let path =
            self.coerce_to_path(slot, &mut contexts, pos, "while coercing a value to a path")?;
        self.store.realise(self, &contexts, pos)?;
        Ok(path)
    }

    fn resolve_file(&self, file: &[u8], pos: Pos) -> Result<Vec<u8>> {
        let resolved = self.store.resolve(self, file, pos)?;
        if self.store.is_dir(self, &resolved, pos)? {
            return self
                .store
                .resolve(self, &path::join(&resolved, b"default.nix"), pos);
        }
        Ok(resolved)
    }

    pub fn missing(&self, path: &[u8], pos: Pos) -> Box<Error> {
        Error::eval(
            pos,
            format!("path '{}' does not exist", String::from_utf8_lossy(path)),
        )
    }
}
