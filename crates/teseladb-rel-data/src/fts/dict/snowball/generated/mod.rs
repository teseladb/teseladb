//! The stemmers of the reference. Written by `scripts/gen-rel-snowball.py`.

mod arabic;
mod armenian;
mod basque;
mod catalan;
mod danish;
mod dutch;
mod dutch_porter;
mod english;
mod esperanto;
mod estonian;
mod finnish;
mod french;
mod german;
mod greek;
mod hindi;
mod hungarian;
mod indonesian;
mod irish;
mod italian;
mod lithuanian;
mod nepali;
mod norwegian;
mod polish;
mod porter;
mod portuguese;
mod romanian;
mod russian;
mod serbian;
mod spanish;
mod swedish;
mod tamil;
mod turkish;
mod yiddish;

use super::word::{Stem, Word};

/// The stemmers, by their names.
pub static STEMMERS: &[(&str, fn(&mut Word) -> Stem)] = &[
    ("arabic", arabic::stem),
    ("armenian", armenian::stem),
    ("basque", basque::stem),
    ("catalan", catalan::stem),
    ("danish", danish::stem),
    ("dutch", dutch::stem),
    ("dutch_porter", dutch_porter::stem),
    ("english", english::stem),
    ("esperanto", esperanto::stem),
    ("estonian", estonian::stem),
    ("finnish", finnish::stem),
    ("french", french::stem),
    ("german", german::stem),
    ("greek", greek::stem),
    ("hindi", hindi::stem),
    ("hungarian", hungarian::stem),
    ("indonesian", indonesian::stem),
    ("irish", irish::stem),
    ("italian", italian::stem),
    ("lithuanian", lithuanian::stem),
    ("nepali", nepali::stem),
    ("norwegian", norwegian::stem),
    ("polish", polish::stem),
    ("porter", porter::stem),
    ("portuguese", portuguese::stem),
    ("romanian", romanian::stem),
    ("russian", russian::stem),
    ("serbian", serbian::stem),
    ("spanish", spanish::stem),
    ("swedish", swedish::stem),
    ("tamil", tamil::stem),
    ("turkish", turkish::stem),
    ("yiddish", yiddish::stem),
];
