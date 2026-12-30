use crate::{
    error::{Error, Result},
    eval::{Contexts, Eval},
    pos::Pos,
    value::Value,
};

impl<'a> Eval<'a> {
    pub fn write_json(
        &self,
        _out: &mut Vec<u8>,
        _value: Value<'a>,
        _contexts: &mut Contexts<'a>,
        pos: Pos,
        _copy_paths: bool,
    ) -> Result<()> {
        Err(Error::eval(pos, "JSON is not supported yet"))
    }
}

pub fn quote(out: &mut Vec<u8>, text: &[u8], _pos: Pos) -> Result<()> {
    out.push(b'"');
    out.extend_from_slice(text);
    out.push(b'"');
    Ok(())
}
