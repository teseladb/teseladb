//! A collation with rules that somebody wrote: they go after those of a locale, and all of them together are built over the
//! root (ICU's `ucol_openRules` over what `ucol_getRules` gives).

use std::fmt;
use std::sync::OnceLock;

use crate::Collation;
use crate::builder::{BuildError, Builder, RuleSource};
use crate::reorder::Reordering;
use crate::root::{Root, root, tables};
use crate::root_elements::RootElements;
use crate::rule_texts::rule_texts;
use crate::scripts::{code_of, reordering_of};
use crate::tailored::Tailored;
use crate::tailoring::{locale_model, over_root};

/// What the builder asks the root for.
struct Ground {
    elements: RootElements,
    variable_top: u32,
    han_first_primary: u32,
}

fn ground() -> &'static Ground {
    static GROUND: OnceLock<Ground> = OnceLock::new();
    GROUND.get_or_init(|| {
        let tables = tables();
        Ground {
            elements: RootElements::new(&tables, &rule_texts().homeless),
            variable_top: tables.variable_top,
            han_first_primary: tables.han_first_primary().expect("the root has the Han script"),
        }
    })
}

/// A collation made with rules.
pub struct RuleCollation {
    options: Collation,
    mappings: Tailored<'static, Root>,
    reorder: Option<Reordering>,
    /// The rules of the locale and the others.
    rules: String,
}

impl RuleCollation {
    /// The collation of a `locale` with some rules after its own. The options are those that the rules set.
    pub fn new(locale: &str, rules: &str) -> Result<RuleCollation, BuildError> {
        let (texts, from) = (rule_texts(), locale_model().resolve(locale));
        let own = texts.rules(&from.locale, &from.collation).unwrap_or_default();
        // The end of the line ends a comment that the rules of the locale could end with.
        let rules = format!("{own}\n{rules}");
        let ground = ground();
        let (top, han) = (ground.variable_top, ground.han_first_primary);
        let built = Builder::new(root(), &ground.elements, texts, top, han).build(&rules)?;
        let codes = built.settings.reorder.as_deref().unwrap_or_default();
        let codes: Option<Vec<String>> = codes.iter().map(|name| code_of(name)).collect();
        let codes = codes.ok_or_else(|| BuildError::invalid("[reorder] of an unknown script"))?;
        let reorder = reordering_of(&codes)
            .ok_or_else(|| BuildError::argument("[reorder] of a script that is there twice"))?;
        // A comparison of the reference looks at the marks in order whatever the option says.
        let mut options = Collation::default();
        options.apply(&built.settings);
        options.normalization = true;
        let mappings = over_root(&built.suppressed, &built.mappings);
        Ok(RuleCollation { options, mappings, reorder, rules })
    }

    /// The sort key of a string.
    pub fn sort_key(&self, s: &str) -> Vec<u8> {
        let cps: Vec<u32> = s.chars().map(u32::from).collect();
        self.options.sort_key_in(&self.mappings, root(), self.reorder.as_ref(), &cps)
    }
}

impl fmt::Debug for RuleCollation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuleCollation").field("rules", &self.rules).finish_non_exhaustive()
    }
}

/// The rules say all of it.
impl PartialEq for RuleCollation {
    fn eq(&self, other: &RuleCollation) -> bool {
        self.rules == other.rules
    }
}
