//! Double metaphone: how an English word sounds, and how it would if the name came from another language.

/// The sounds a letter adds to each code, and how many letters it takes.
type Sounds = (&'static str, &'static str, usize);

/// The longest code.
const LENGTH: usize = 4;
/// What goes after the word, so that looking past its end finds no letter.
pub(super) const PADDING: &str = "     ";

struct Word<'a> {
    /// The word in upper case with its padding.
    text: &'a [u8],
    /// Its length as it was given.
    length: isize,
    /// Whether it looks Slavic or Germanic.
    slavic: bool,
}

impl Word<'_> {
    fn at(&self, place: isize) -> u8 {
        usize::try_from(place).ok().and_then(|p| self.text.get(p)).copied().unwrap_or(0)
    }

    fn vowel(&self, place: isize) -> bool {
        matches!(self.at(place), b'A' | b'E' | b'I' | b'O' | b'U' | b'Y')
    }

    /// Whether one of these is at a place.
    fn any(&self, place: isize, texts: &[&str]) -> bool {
        usize::try_from(place)
            .ok()
            .and_then(|p| self.text.get(p..))
            .is_some_and(|rest| texts.iter().any(|t| rest.starts_with(t.as_bytes())))
    }

    /// Whether it starts as a Germanic name does.
    fn germanic(&self) -> bool {
        self.any(0, &["VAN ", "VON ", "SCH"])
    }

    /// The length of a letter that may be double.
    fn double(&self, i: isize, letter: u8) -> usize {
        if self.at(i + 1) == letter { 2 } else { 1 }
    }

    fn sounds(&self, i: isize) -> Sounds {
        let last = self.length - 1;
        match self.at(i) {
            b'A' | b'E' | b'I' | b'O' | b'U' | b'Y' if i == 0 => ("A", "A", 1),
            // "-mb", as in "dumb", is skipped with the M.
            b'B' => ("P", "P", self.double(i, b'B')),
            // A C with a cedilla in a single-byte encoding.
            0xc7 => ("S", "S", 1),
            b'C' => self.c(i),
            b'D' => self.d(i),
            b'F' => ("F", "F", self.double(i, b'F')),
            b'G' => self.g(i),
            // Only before a vowel and first or after another one.
            b'H' if (i == 0 || self.vowel(i - 1)) && self.vowel(i + 1) => ("H", "H", 2),
            b'J' => self.j(i, last),
            b'K' => ("K", "K", self.double(i, b'K')),
            b'L' => self.l(i, last),
            b'M' => {
                // "dumb", "thumb"
                let silent_b =
                    self.any(i - 1, &["UMB"]) && (i + 1 == last || self.any(i + 2, &["ER"]));
                ("M", "M", if silent_b { 2 } else { self.double(i, b'M') })
            }
            b'N' => ("N", "N", self.double(i, b'N')),
            // An N with a tilde in a single-byte encoding.
            0xd1 => ("N", "N", 1),
            b'P' if self.at(i + 1) == b'H' => ("F", "F", 2),
            // "campbell", "raspberry"
            b'P' => ("P", "P", if self.any(i + 1, &["P", "B"]) { 2 } else { 1 }),
            b'Q' => ("K", "K", self.double(i, b'Q')),
            b'R' => {
                // French, as "rogier", but not "hochmeier".
                let french = i == last
                    && !self.slavic
                    && self.any(i - 2, &["IE"])
                    && !self.any(i - 4, &["ME", "MA"]);
                (if french { "" } else { "R" }, "R", self.double(i, b'R'))
            }
            b'S' => self.s(i, last),
            b'T' => self.t(i),
            b'V' => ("F", "F", self.double(i, b'V')),
            b'W' => self.w(i, last),
            b'X' => {
                // French, as "breaux".
                let silent = i == last
                    && (self.any(i - 3, &["IAU", "EAU"]) || self.any(i - 2, &["AU", "OU"]));
                let taken = if self.any(i + 1, &["C", "X"]) { 2 } else { 1 };
                if silent { ("", "", taken) } else { ("KS", "KS", taken) }
            }
            b'Z' => self.z(i),
            _ => ("", "", 1),
        }
    }

    fn c(&self, i: isize) -> Sounds {
        let germanic = i > 1
            && !self.vowel(i - 2)
            && self.any(i - 1, &["ACH"])
            && self.at(i + 2) != b'I'
            && (self.at(i + 2) != b'E' || self.any(i - 2, &["BACHER", "MACHER"]));
        if germanic {
            return ("K", "K", 2);
        }
        if i == 0 && self.any(i, &["CAESAR"]) {
            return ("S", "S", 2);
        }
        // Italian "chianti".
        if self.any(i, &["CHIA"]) {
            return ("K", "K", 2);
        }
        if self.any(i, &["CH"]) {
            return self.ch(i);
        }
        // "czerny"
        if self.any(i, &["CZ"]) && !self.any(i - 2, &["WICZ"]) {
            return ("S", "X", 2);
        }
        // "focaccia"
        if self.any(i + 1, &["CIA"]) {
            return ("X", "X", 3);
        }
        // A double C, but not in "McClellan".
        if self.any(i, &["CC"]) && !(i == 1 && self.at(0) == b'M') {
            // "bellocchio" but not "bacchus"
            if !self.any(i + 2, &["I", "E", "H"]) || self.any(i + 2, &["HU"]) {
                return ("K", "K", 2);
            }
            // "accident", "accede", "succeed", or "bacci", "bertucci" and other Italian ones
            let english =
                (i == 1 && self.at(i - 1) == b'A') || self.any(i - 1, &["UCCEE", "UCCES"]);
            return if english { ("KS", "KS", 3) } else { ("X", "X", 3) };
        }
        if self.any(i, &["CK", "CG", "CQ"]) {
            return ("K", "K", 2);
        }
        if self.any(i, &["CI", "CE", "CY"]) {
            let italian = self.any(i, &["CIO", "CIE", "CIA"]);
            return ("S", if italian { "X" } else { "S" }, 2);
        }
        // "mac caffrey", "mac gregor"
        let taken = if self.any(i + 1, &[" C", " Q", " G"]) {
            3
        } else if self.any(i + 1, &["C", "K", "Q"]) && !self.any(i + 1, &["CE", "CI"]) {
            2
        } else {
            1
        };
        ("K", "K", taken)
    }

    fn ch(&self, i: isize) -> Sounds {
        // "michael"
        if i > 0 && self.any(i, &["CHAE"]) {
            return ("K", "X", 2);
        }
        // Greek roots, as "chemistry", "chorus".
        if i == 0
            && self.any(i + 1, &["HARAC", "HARIS", "HOR", "HYM", "HIA", "HEM"])
            && !self.any(0, &["CHORE"])
        {
            return ("K", "K", 2);
        }
        let hard = self.germanic()
            // "architect" but not "arch", "orchestra", "orchid"
            || self.any(i - 2, &["ORCHES", "ARCHIT", "ORCHID"])
            || self.any(i + 2, &["T", "S"])
            // "wachtler", "wechsler", but not "tichner"
            || ((i == 0 || self.any(i - 1, &["A", "O", "U", "E"]))
                && self.any(i + 2, &["L", "R", "N", "M", "B", "H", "F", "V", "W", " "]));
        if hard || (i > 0 && self.any(0, &["MC"])) {
            ("K", "K", 2)
        } else if i > 0 {
            ("X", "K", 2)
        } else {
            ("X", "X", 2)
        }
    }

    fn d(&self, i: isize) -> Sounds {
        if self.any(i, &["DG"]) {
            // "edge" and "edgar"
            let soft = self.any(i + 2, &["I", "E", "Y"]);
            return if soft { ("J", "J", 3) } else { ("TK", "TK", 2) };
        }
        ("T", "T", if self.any(i, &["DT", "DD"]) { 2 } else { 1 })
    }

    fn g(&self, i: isize) -> Sounds {
        let next = self.at(i + 1);
        if next == b'H' {
            return self.gh(i);
        }
        if next == b'N' {
            return if i == 1 && self.vowel(0) && !self.slavic {
                ("KN", "N", 2)
            } else if !self.any(i + 2, &["EY"]) && !self.slavic {
                ("N", "KN", 2)
            } else {
                ("KN", "KN", 2)
            };
        }
        // "tagliaro"
        if self.any(i + 1, &["LI"]) && !self.slavic {
            return ("KL", "L", 2);
        }
        let start = ["ES", "EP", "EB", "EL", "EY", "IB", "IL", "IN", "IE", "EI", "ER"].as_slice();
        if i == 0 && (next == b'Y' || self.any(i + 1, start)) {
            return ("K", "J", 2);
        }
        if (self.any(i + 1, &["ER"]) || next == b'Y')
            && !self.any(0, &["DANGER", "RANGER", "MANGER"])
            && !self.any(i - 1, &["E", "I", "RGY", "OGY"])
        {
            return ("K", "J", 2);
        }
        // Italian, as "biaggi".
        if self.any(i + 1, &["E", "I", "Y"]) || self.any(i - 1, &["AGGI", "OGGI"]) {
            return if self.germanic() || self.any(i + 1, &["ET"]) {
                ("K", "K", 2)
            } else if self.any(i + 1, &["IER "]) {
                // Always soft with a French ending.
                ("J", "J", 2)
            } else {
                ("J", "K", 2)
            };
        }
        ("K", "K", self.double(i, b'G'))
    }

    fn gh(&self, i: isize) -> Sounds {
        if i > 0 && !self.vowel(i - 1) {
            return ("K", "K", 2);
        }
        if i == 0 {
            // "ghislane", "ghiradelli"
            return if self.at(i + 2) == b'I' { ("J", "J", 2) } else { ("K", "K", 2) };
        }
        // Parker's rule: "hugh", "bough", "broughton".
        if (i > 1 && self.any(i - 2, &["B", "H", "D"]))
            || (i > 2 && self.any(i - 3, &["B", "H", "D"]))
            || (i > 3 && self.any(i - 4, &["B", "H"]))
        {
            return ("", "", 2);
        }
        // "laugh", "McLaughlin", "cough", "gough", "rough", "tough"
        if i > 2 && self.at(i - 1) == b'U' && self.any(i - 3, &["C", "G", "L", "R", "T"]) {
            return ("F", "F", 2);
        }
        if self.at(i - 1) == b'I' { ("", "", 2) } else { ("K", "K", 2) }
    }

    fn j(&self, i: isize, last: isize) -> Sounds {
        // Spanish, as "jose", "san jacinto".
        let san = self.any(0, &["SAN "]);
        if self.any(i, &["JOSE"]) || san {
            let alone = (i == 0 && self.at(i + 4) == b' ') || san;
            return (if alone { "H" } else { "J" }, "H", 1);
        }
        let taken = self.double(i, b'J');
        if i == 0 {
            // Yankelovich and Jankelowicz
            ("J", "A", taken)
        } else if self.vowel(i - 1) && !self.slavic && matches!(self.at(i + 1), b'A' | b'O') {
            // Spanish, as "bajador".
            ("J", "H", taken)
        } else if i == last {
            ("J", "", taken)
        } else if !self.any(i + 1, &["L", "T", "K", "S", "N", "M", "B", "Z"])
            && !self.any(i - 1, &["S", "K", "L"])
        {
            ("J", "J", taken)
        } else {
            ("", "", taken)
        }
    }

    fn l(&self, i: isize, last: isize) -> Sounds {
        if self.at(i + 1) != b'L' {
            return ("L", "L", 1);
        }
        // Spanish, as "cabrillo", "gallegos".
        let spanish = (i == self.length - 3 && self.any(i - 1, &["ILLO", "ILLA", "ALLE"]))
            || ((self.any(last - 1, &["AS", "OS"]) || self.any(last, &["A", "O"]))
                && self.any(i - 1, &["ALLE"]));
        ("L", if spanish { "" } else { "L" }, 2)
    }

    fn s(&self, i: isize, last: isize) -> Sounds {
        // "island", "isle", "carlisle", "carlysle"
        if self.any(i - 1, &["ISL", "YSL"]) {
            return ("", "", 1);
        }
        if i == 0 && self.any(i, &["SUGAR"]) {
            return ("X", "S", 1);
        }
        if self.any(i, &["SH"]) {
            let germanic = self.any(i + 1, &["HEIM", "HOEK", "HOLM", "HOLZ"]);
            return if germanic { ("S", "S", 2) } else { ("X", "X", 2) };
        }
        // Italian and Armenian.
        if self.any(i, &["SIO", "SIA"]) {
            return ("S", if self.slavic { "S" } else { "X" }, 3);
        }
        // "smith" is as "schmidt" and "snider" as "schneider"; "-sz-" is Slavic, though in Hungarian it is an S.
        let z = self.any(i + 1, &["Z"]);
        if z || (i == 0 && self.any(i + 1, &["M", "N", "L", "W"])) {
            return ("S", "X", if z { 2 } else { 1 });
        }
        if self.any(i, &["SC"]) {
            return self.sc(i);
        }
        // French, as "resnais", "artois".
        let french = i == last && self.any(i - 2, &["AI", "OI"]);
        let taken = if self.any(i + 1, &["S", "Z"]) { 2 } else { 1 };
        (if french { "" } else { "S" }, "S", taken)
    }

    fn sc(&self, i: isize) -> Sounds {
        if self.at(i + 2) != b'H' {
            let soft = self.any(i + 2, &["I", "E", "Y"]);
            return if soft { ("S", "S", 3) } else { ("SK", "SK", 3) };
        }
        // "schermerhorn", "schenker"
        if self.any(i + 3, &["ER", "EN"]) {
            return ("X", "SK", 3);
        }
        // Dutch, as "school", "schooner".
        if self.any(i + 3, &["OO", "UY", "ED", "EM"]) {
            return ("SK", "SK", 3);
        }
        let consonant = i == 0 && !self.vowel(3) && self.at(3) != b'W';
        ("X", if consonant { "S" } else { "X" }, 3)
    }

    fn t(&self, i: isize) -> Sounds {
        if self.any(i, &["TION", "TIA", "TCH"]) {
            return ("X", "X", 3);
        }
        if self.any(i, &["TH", "TTH"]) {
            // "thomas", "thames" or Germanic
            let hard = self.any(i + 2, &["OM", "AM"]) || self.germanic();
            return (if hard { "T" } else { "0" }, "T", 2);
        }
        ("T", "T", if self.any(i + 1, &["T", "D"]) { 2 } else { 1 })
    }

    fn w(&self, i: isize, last: isize) -> Sounds {
        if self.any(i, &["WR"]) {
            return ("R", "R", 2);
        }
        // "Wasserman" is as "Vasserman", and "Uomo" as "Womo".
        let vowel = i == 0 && self.vowel(i + 1);
        let start = vowel || (i == 0 && self.any(i, &["WH"]));
        // "Arnow" is as "Arnoff".
        if (i == last && self.vowel(i - 1))
            || self.any(i - 1, &["EWSKI", "EWSKY", "OWSKI", "OWSKY"])
            || self.any(0, &["SCH"])
        {
            return ("", "F", 1);
        }
        // Polish, as "filipowicz".
        if self.any(i, &["WICZ", "WITZ"]) {
            return if vowel { ("ATS", "FFX", 4) } else { ("TS", "FX", 4) };
        }
        match (start, vowel) {
            (true, true) => ("A", "F", 1),
            (true, false) => ("A", "A", 1),
            _ => ("", "", 1),
        }
    }

    fn z(&self, i: isize) -> Sounds {
        // Chinese in Pinyin, as "zhao".
        if self.at(i + 1) == b'H' {
            return ("J", "J", 2);
        }
        let hard = self.any(i + 1, &["ZO", "ZI", "ZA"])
            || (self.slavic && i > 0 && self.at(i - 1) != b'T');
        ("S", if hard { "TS" } else { "S" }, self.double(i, b'Z'))
    }
}

/// The two codes of a word of `length` bytes, given in upper case with its padding.
pub(super) fn codes(upper: &str, length: usize) -> [String; 2] {
    let slavic = ["W", "K", "CZ"].iter().any(|s| upper.contains(s));
    let word = Word { text: upper.as_bytes(), length: length as isize, slavic };
    let mut codes = [String::new(), String::new()];
    let mut i = 0;
    if word.any(0, &["GN", "KN", "PN", "WR", "PS"]) {
        i += 1;
    }
    if word.at(0) == b'X' {
        // An X at the start sounds as a Z, as in "Xavier", and the Z as an S.
        codes = ["S".to_owned(), "S".to_owned()];
        i += 1;
    }
    while (codes[0].len() < LENGTH || codes[1].len() < LENGTH) && i < length {
        let (primary, secondary, taken) = word.sounds(i as isize);
        codes[0].push_str(primary);
        codes[1].push_str(secondary);
        i += taken;
    }
    codes.map(|c| c.chars().take(LENGTH).collect())
}
