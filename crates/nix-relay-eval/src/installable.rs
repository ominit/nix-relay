use std::collections::BTreeSet;

use crate::{
    error::{Error, Result},
    eval::Eval,
    pos::Pos,
    value::{Context, Single, Value},
};

#[derive(Debug, Clone, Copy)]
pub enum Outputs<'n> {
    Default,
    All,
    Named(&'n BTreeSet<String>),
}

pub struct Installable {
    pub drv: String,
    pub outputs: BTreeSet<String>,
}

impl<'a> Eval<'a> {
    pub fn installable(&self, value: Value<'a>, outputs: Outputs<'_>) -> Result<Installable> {
        let pos = Pos::NONE;
        let unsupported = |what: &str| Error::eval(pos, format!("cannot build {what}"));
        if let Value::Str(text) = value {
            return match text.context {
                [Context::Output(Single::Path(drv), output)]
                    if matches!(outputs, Outputs::Default) =>
                {
                    Ok(Installable {
                        drv: self.utf8(drv)?,
                        outputs: BTreeSet::from([self.utf8(output)?]),
                    })
                }
                _ => Err(unsupported("this string")),
            };
        }
        let attrs = self.expect_attrs(value, pos, "while evaluating what to build")?;
        if !self.is_derivation(attrs)? {
            return Err(unsupported("a set that is not a derivation"));
        }
        let drv_path = attrs
            .value(self.known.drv_path)
            .ok_or_else(|| Error::eval(pos, "derivation has no 'drvPath' attribute"))?;
        let doing = "while evaluating the 'drvPath' attribute of a derivation";
        let drv = self.expect_str(self.force(drv_path)?, pos, doing)?;
        if !matches!(drv.context, [Context::DrvClosure(path)] if *path == drv.text) {
            return Err(unsupported(
                "the output of another derivation directly, which is not supported",
            ));
        }
        let drv = self.utf8(drv.text)?;
        let outputs = match outputs {
            Outputs::Named(names) => names.clone(),
            Outputs::All => self
                .derivations
                .read(&drv)
                .map_err(|error| Error::eval(pos, format!("{error:#}")))?
                .outputs
                .keys()
                .cloned()
                .collect(),
            Outputs::Default => self.outputs_to_install(value)?,
        };
        Ok(Installable { drv, outputs })
    }

    fn outputs_to_install(&self, value: Value<'a>) -> Result<BTreeSet<String>> {
        let pos = Pos::NONE;
        let mut found = value;
        for name in [b"meta".as_slice(), b"outputsToInstall"] {
            let Value::Attrs(attrs) = found else {
                return Ok(BTreeSet::from(["out".to_owned()]));
            };
            let Some(next) = attrs.value(self.symbols.intern(name)) else {
                return Ok(BTreeSet::from(["out".to_owned()]));
            };
            found = self.force(next)?;
        }
        let doing = "while evaluating 'meta.outputsToInstall' of a derivation";
        self.expect_list(found, pos, doing)?
            .iter()
            .map(|name| self.utf8(self.expect_plain_str(self.force(*name)?, pos, doing)?))
            .collect()
    }

    fn utf8(&self, text: &[u8]) -> Result<String> {
        crate::instantiate::utf8(text, Pos::NONE)
    }

    pub fn describe(&self, error: &Error) -> String {
        let at = |pos| {
            self.sources
                .locate(pos)
                .map(|location| format!(" at {location}"))
                .unwrap_or_default()
        };
        let mut shown = format!("{error}{}", at(error.pos));
        for (pos, message) in &error.trace {
            shown.push_str(&format!("\n  … {message}{}", at(*pos)));
        }
        shown
    }
}
