//! Glyph-name → Unicode lookup.
//!
//! Subset of the Adobe Glyph List sufficient for academic / English text:
//! ASCII, Latin-1 letters, common punctuation, math operators, Greek, and
//! the f-ligatures. Names not in the table fall through to the `uniXXXX` /
//! `uXXXXXXXX` and `cidNNNN` synthetic conventions.

/// Map a PDF glyph name to its Unicode representation.
pub fn glyph_to_string(name: &str) -> Option<String> {
    if let Some(s) = lookup(name) {
        return Some(s.to_string());
    }
    if let Some(s) = lookup_extra(name) {
        return Some(s.to_string());
    }
    if let Some(s) = zapf_dingbat(name) {
        return Some(s);
    }

    // Adobe Glyph List rules: drop a `.suffix` (`a.sc`, `one.oldstyle`)
    // and read `_` as a ligature of components (`f_f_i`).
    let base = name.split('.').next().unwrap_or("");
    if base.len() < name.len() || base.contains('_') {
        let mut out = String::new();
        for part in base.split('_') {
            if part.is_empty() {
                return None;
            }
            out.push_str(&glyph_to_string(part)?);
        }
        return Some(out);
    }

    if let Some(rest) = name.strip_prefix("uni") {
        return decode_uni_sequence(rest);
    }
    if let Some(rest) = name.strip_prefix('u') {
        if let Some(c) = parse_hex_char(rest) {
            return Some(c.to_string());
        }
    }

    // ".notdef" and unknown names: emit nothing rather than guess.
    None
}

fn decode_uni_sequence(rest: &str) -> Option<String> {
    // `uni` glyph names concatenate one or more 4-digit hex codes.
    if rest.is_empty() || rest.len() % 4 != 0 {
        return None;
    }
    let mut out = String::new();
    for chunk in rest.as_bytes().chunks(4) {
        // `rest` is borrowed from a &str, so every chunk slice is also
        // valid utf-8 — only the hex parse can fail.
        let hex = std::str::from_utf8(chunk).expect("substring of utf-8");
        let cp = u32::from_str_radix(hex, 16).ok()?;
        let ch = char::from_u32(cp)?;
        out.push(ch);
    }
    Some(out)
}

fn parse_hex_char(s: &str) -> Option<char> {
    // 4 to 6 hex digits per the convention.
    if !(4..=6).contains(&s.len()) {
        return None;
    }
    let cp = u32::from_str_radix(s, 16).ok()?;
    char::from_u32(cp)
}

fn lookup(name: &str) -> Option<&'static str> {
    Some(match name {
        // Single ASCII letters & digits - many PDFs use these as glyph names.
        "A" => "A",
        "B" => "B",
        "C" => "C",
        "D" => "D",
        "E" => "E",
        "F" => "F",
        "G" => "G",
        "H" => "H",
        "I" => "I",
        "J" => "J",
        "K" => "K",
        "L" => "L",
        "M" => "M",
        "N" => "N",
        "O" => "O",
        "P" => "P",
        "Q" => "Q",
        "R" => "R",
        "S" => "S",
        "T" => "T",
        "U" => "U",
        "V" => "V",
        "W" => "W",
        "X" => "X",
        "Y" => "Y",
        "Z" => "Z",
        "a" => "a",
        "b" => "b",
        "c" => "c",
        "d" => "d",
        "e" => "e",
        "f" => "f",
        "g" => "g",
        "h" => "h",
        "i" => "i",
        "j" => "j",
        "k" => "k",
        "l" => "l",
        "m" => "m",
        "n" => "n",
        "o" => "o",
        "p" => "p",
        "q" => "q",
        "r" => "r",
        "s" => "s",
        "t" => "t",
        "u" => "u",
        "v" => "v",
        "w" => "w",
        "x" => "x",
        "y" => "y",
        "z" => "z",
        "zero" => "0",
        "one" => "1",
        "two" => "2",
        "three" => "3",
        "four" => "4",
        "five" => "5",
        "six" => "6",
        "seven" => "7",
        "eight" => "8",
        "nine" => "9",

        // ASCII punctuation
        "space" => " ",
        "nbspace" => "\u{00A0}",
        "nbsp" => "\u{00A0}",
        "exclam" => "!",
        "quotedbl" => "\"",
        "numbersign" => "#",
        "dollar" => "$",
        "percent" => "%",
        "ampersand" => "&",
        "quotesingle" => "'",
        "quoteright" => "\u{2019}",
        "quoteleft" => "\u{2018}",
        "parenleft" => "(",
        "parenright" => ")",
        "asterisk" => "*",
        "plus" => "+",
        "comma" => ",",
        "hyphen" => "-",
        "minus" => "\u{2212}",
        "period" => ".",
        "slash" => "/",
        "colon" => ":",
        "semicolon" => ";",
        "less" => "<",
        "equal" => "=",
        "greater" => ">",
        "question" => "?",
        "at" => "@",
        "bracketleft" => "[",
        "backslash" => "\\",
        "bracketright" => "]",
        "asciicircum" => "^",
        "underscore" => "_",
        "grave" => "`",
        "braceleft" => "{",
        "bar" => "|",
        "braceright" => "}",
        "asciitilde" => "~",

        // Latin-1 punctuation
        "exclamdown" => "\u{00A1}",
        "cent" => "\u{00A2}",
        "sterling" => "\u{00A3}",
        "currency" => "\u{00A4}",
        "yen" => "\u{00A5}",
        "brokenbar" => "\u{00A6}",
        "section" => "\u{00A7}",
        "dieresis" => "\u{00A8}",
        "copyright" => "\u{00A9}",
        "ordfeminine" => "\u{00AA}",
        "guillemotleft" => "\u{00AB}",
        "logicalnot" => "\u{00AC}",
        "registered" => "\u{00AE}",
        "macron" => "\u{00AF}",
        "degree" => "\u{00B0}",
        "plusminus" => "\u{00B1}",
        "twosuperior" => "\u{00B2}",
        "threesuperior" => "\u{00B3}",
        "acute" => "\u{00B4}",
        "mu" => "\u{03BC}",
        "paragraph" => "\u{00B6}",
        "periodcentered" => "\u{00B7}",
        "cedilla" => "\u{00B8}",
        "onesuperior" => "\u{00B9}",
        "ordmasculine" => "\u{00BA}",
        "guillemotright" => "\u{00BB}",
        "onequarter" => "\u{00BC}",
        "onehalf" => "\u{00BD}",
        "threequarters" => "\u{00BE}",
        "questiondown" => "\u{00BF}",

        // Latin accented uppercase
        "Agrave" => "\u{00C0}",
        "Aacute" => "\u{00C1}",
        "Acircumflex" => "\u{00C2}",
        "Atilde" => "\u{00C3}",
        "Adieresis" => "\u{00C4}",
        "Aring" => "\u{00C5}",
        "AE" => "\u{00C6}",
        "Ccedilla" => "\u{00C7}",
        "Egrave" => "\u{00C8}",
        "Eacute" => "\u{00C9}",
        "Ecircumflex" => "\u{00CA}",
        "Edieresis" => "\u{00CB}",
        "Igrave" => "\u{00CC}",
        "Iacute" => "\u{00CD}",
        "Icircumflex" => "\u{00CE}",
        "Idieresis" => "\u{00CF}",
        "Eth" => "\u{00D0}",
        "Ntilde" => "\u{00D1}",
        "Ograve" => "\u{00D2}",
        "Oacute" => "\u{00D3}",
        "Ocircumflex" => "\u{00D4}",
        "Otilde" => "\u{00D5}",
        "Odieresis" => "\u{00D6}",
        "multiply" => "\u{00D7}",
        "Oslash" => "\u{00D8}",
        "Ugrave" => "\u{00D9}",
        "Uacute" => "\u{00DA}",
        "Ucircumflex" => "\u{00DB}",
        "Udieresis" => "\u{00DC}",
        "Yacute" => "\u{00DD}",
        "Thorn" => "\u{00DE}",
        "germandbls" => "\u{00DF}",

        // Latin accented lowercase
        "agrave" => "\u{00E0}",
        "aacute" => "\u{00E1}",
        "acircumflex" => "\u{00E2}",
        "atilde" => "\u{00E3}",
        "adieresis" => "\u{00E4}",
        "aring" => "\u{00E5}",
        "ae" => "\u{00E6}",
        "ccedilla" => "\u{00E7}",
        "egrave" => "\u{00E8}",
        "eacute" => "\u{00E9}",
        "ecircumflex" => "\u{00EA}",
        "edieresis" => "\u{00EB}",
        "igrave" => "\u{00EC}",
        "iacute" => "\u{00ED}",
        "icircumflex" => "\u{00EE}",
        "idieresis" => "\u{00EF}",
        "eth" => "\u{00F0}",
        "ntilde" => "\u{00F1}",
        "ograve" => "\u{00F2}",
        "oacute" => "\u{00F3}",
        "ocircumflex" => "\u{00F4}",
        "otilde" => "\u{00F5}",
        "odieresis" => "\u{00F6}",
        "divide" => "\u{00F7}",
        "oslash" => "\u{00F8}",
        "ugrave" => "\u{00F9}",
        "uacute" => "\u{00FA}",
        "ucircumflex" => "\u{00FB}",
        "udieresis" => "\u{00FC}",
        "yacute" => "\u{00FD}",
        "thorn" => "\u{00FE}",
        "ydieresis" => "\u{00FF}",
        "Ydieresis" => "\u{0178}",

        // Common typographic punctuation
        "quotedblleft" => "\u{201C}",
        "quotedblright" => "\u{201D}",
        "quotesinglbase" => "\u{201A}",
        "quotedblbase" => "\u{201E}",
        "endash" => "\u{2013}",
        "emdash" => "\u{2014}",
        "ellipsis" => "\u{2026}",
        "bullet" => "\u{2022}",
        "dagger" => "\u{2020}",
        "daggerdbl" => "\u{2021}",
        "guilsinglleft" => "\u{2039}",
        "guilsinglright" => "\u{203A}",
        "perthousand" => "\u{2030}",
        "trademark" => "\u{2122}",
        "fraction" => "\u{2044}",
        "Euro" => "\u{20AC}",
        "florin" => "\u{0192}",
        "Scaron" => "\u{0160}",
        "scaron" => "\u{0161}",
        "Zcaron" => "\u{017D}",
        "zcaron" => "\u{017E}",
        "OE" => "\u{0152}",
        "oe" => "\u{0153}",
        "Lslash" => "\u{0141}",
        "lslash" => "\u{0142}",
        "circumflex" => "\u{02C6}",
        "caron" => "\u{02C7}",
        "tilde" => "\u{02DC}",
        "breve" => "\u{02D8}",
        "dotaccent" => "\u{02D9}",
        "ring" => "\u{02DA}",
        "hungarumlaut" => "\u{02DD}",
        "ogonek" => "\u{02DB}",
        "dotlessi" => "\u{0131}",

        // f-ligatures (frequently emitted by TeX)
        "fi" => "fi",
        "fl" => "fl",
        "ff" => "ff",
        "ffi" => "ffi",
        "ffl" => "ffl",

        // Greek upper
        "Alpha" => "\u{0391}",
        "Beta" => "\u{0392}",
        "Gamma" => "\u{0393}",
        "Delta" => "\u{0394}",
        "Epsilon" => "\u{0395}",
        "Zeta" => "\u{0396}",
        "Eta" => "\u{0397}",
        "Theta" => "\u{0398}",
        "Iota" => "\u{0399}",
        "Kappa" => "\u{039A}",
        "Lambda" => "\u{039B}",
        "Mu" => "\u{039C}",
        "Nu" => "\u{039D}",
        "Xi" => "\u{039E}",
        "Omicron" => "\u{039F}",
        "Pi" => "\u{03A0}",
        "Rho" => "\u{03A1}",
        "Sigma" => "\u{03A3}",
        "Tau" => "\u{03A4}",
        "Upsilon" => "\u{03A5}",
        "Phi" => "\u{03A6}",
        "Chi" => "\u{03A7}",
        "Psi" => "\u{03A8}",
        "Omega" => "\u{03A9}",

        // Greek lower
        "alpha" => "\u{03B1}",
        "beta" => "\u{03B2}",
        "gamma" => "\u{03B3}",
        "delta" => "\u{03B4}",
        "epsilon" => "\u{03B5}",
        "zeta" => "\u{03B6}",
        "eta" => "\u{03B7}",
        "theta" => "\u{03B8}",
        "iota" => "\u{03B9}",
        "kappa" => "\u{03BA}",
        "lambda" => "\u{03BB}",
        "nu" => "\u{03BD}",
        "xi" => "\u{03BE}",
        "omicron" => "\u{03BF}",
        "pi" => "\u{03C0}",
        "rho" => "\u{03C1}",
        "sigma" => "\u{03C3}",
        "tau" => "\u{03C4}",
        "upsilon" => "\u{03C5}",
        "phi" => "\u{03C6}",
        "chi" => "\u{03C7}",
        "psi" => "\u{03C8}",
        "omega" => "\u{03C9}",
        "theta1" => "\u{03D1}",
        "phi1" => "\u{03D5}",
        "omega1" => "\u{03D6}",
        "sigma1" => "\u{03C2}",

        // Math operators that show up in our sample paper
        "summation" => "\u{2211}",
        "product" => "\u{220F}",
        "integral" => "\u{222B}",
        "partialdiff" => "\u{2202}",
        "radical" => "\u{221A}",
        "infinity" => "\u{221E}",
        "approxequal" => "\u{2248}",
        "notequal" => "\u{2260}",
        "lessequal" => "\u{2264}",
        "greaterequal" => "\u{2265}",
        "congruent" => "\u{2245}",
        "existential" => "\u{2203}",
        "universal" => "\u{2200}",
        "suchthat" => "\u{220B}",
        "asteriskmath" => "\u{2217}",
        "lozenge" => "\u{25CA}",

        _ => return None,
    })
}

fn lookup_extra(name: &str) -> Option<&'static str> {
    EXTRA_GLYPHS
        .binary_search_by(|(n, _)| (*n).cmp(name))
        .ok()
        .map(|i| EXTRA_GLYPHS[i].1)
}

fn zapf_dingbat(name: &str) -> Option<String> {
    let rest = name.strip_prefix('a')?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: usize = rest.parse().ok()?;
    let ch = *ZAPF_DINGBAT.get(n)?;
    if ch == '\0' {
        None
    } else {
        Some(ch.to_string())
    }
}

/// MacExpert and Symbol glyph names that the Latin/Greek table does not cover.
/// Small-caps and old-style figures map to the corresponding base letters
/// and digits so extracted Markdown stays searchable.
const EXTRA_GLYPHS: &[(&str, &str)] = &[
    ("AEsmall", "\u{00C6}"),
    ("Aacutesmall", "\u{00C1}"),
    ("Acircumflexsmall", "\u{00C2}"),
    ("Acutesmall", "\u{00B4}"),
    ("Adieresissmall", "\u{00C4}"),
    ("Agravesmall", "\u{00C0}"),
    ("Aringsmall", "\u{00C5}"),
    ("Asmall", "A"),
    ("Atildesmall", "\u{00C3}"),
    ("Brevesmall", "\u{02D8}"),
    ("Bsmall", "B"),
    ("Caronsmall", "\u{02C7}"),
    ("Ccedillasmall", "\u{00C7}"),
    ("Cedillasmall", "\u{00B8}"),
    ("Circumflexsmall", "\u{02C6}"),
    ("Csmall", "C"),
    ("Dieresissmall", "\u{00A8}"),
    ("Dotaccentsmall", "\u{02D9}"),
    ("Dsmall", "D"),
    ("Eacutesmall", "\u{00C9}"),
    ("Ecircumflexsmall", "\u{00CA}"),
    ("Edieresissmall", "\u{00CB}"),
    ("Egravesmall", "\u{00C8}"),
    ("Esmall", "E"),
    ("Ethsmall", "\u{00D0}"),
    ("Fsmall", "F"),
    ("Gravesmall", "`"),
    ("Gsmall", "G"),
    ("Hsmall", "H"),
    ("Hungarumlautsmall", "\u{02DD}"),
    ("Iacutesmall", "\u{00CD}"),
    ("Icircumflexsmall", "\u{00CE}"),
    ("Idieresissmall", "\u{00CF}"),
    ("Ifraktur", "\u{2111}"),
    ("Igravesmall", "\u{00CC}"),
    ("Ismall", "I"),
    ("Jsmall", "J"),
    ("Ksmall", "K"),
    ("Lslashsmall", "\u{0141}"),
    ("Lsmall", "L"),
    ("Macronsmall", "\u{00AF}"),
    ("Msmall", "M"),
    ("Nsmall", "N"),
    ("Ntildesmall", "\u{00D1}"),
    ("OEsmall", "\u{0152}"),
    ("Oacutesmall", "\u{00D3}"),
    ("Ocircumflexsmall", "\u{00D4}"),
    ("Odieresissmall", "\u{00D6}"),
    ("Ogoneksmall", "\u{02DB}"),
    ("Ogravesmall", "\u{00D2}"),
    ("Oslashsmall", "\u{00D8}"),
    ("Osmall", "O"),
    ("Otildesmall", "\u{00D5}"),
    ("Psmall", "P"),
    ("Qsmall", "Q"),
    ("Rfraktur", "\u{211C}"),
    ("Ringsmall", "\u{02DA}"),
    ("Rsmall", "R"),
    ("Scaronsmall", "\u{0160}"),
    ("Ssmall", "S"),
    ("Thornsmall", "\u{00DE}"),
    ("Tildesmall", "\u{02DC}"),
    ("Tsmall", "T"),
    ("Uacutesmall", "\u{00DA}"),
    ("Ucircumflexsmall", "\u{00DB}"),
    ("Udieresissmall", "\u{00DC}"),
    ("Ugravesmall", "\u{00D9}"),
    ("Upsilon1", "\u{03D2}"),
    ("Usmall", "U"),
    ("Vsmall", "V"),
    ("Wsmall", "W"),
    ("Xsmall", "X"),
    ("Yacutesmall", "\u{00DD}"),
    ("Ydieresissmall", "\u{0178}"),
    ("Ysmall", "Y"),
    ("Zcaronsmall", "\u{017D}"),
    ("Zsmall", "Z"),
    ("aleph", "\u{2135}"),
    ("ampersandsmall", "&"),
    ("angle", "\u{2220}"),
    ("angleleft", "\u{2329}"),
    ("angleright", "\u{232A}"),
    ("arrowboth", "\u{2194}"),
    ("arrowdblboth", "\u{21D4}"),
    ("arrowdbldown", "\u{21D3}"),
    ("arrowdblleft", "\u{21D0}"),
    ("arrowdblright", "\u{21D2}"),
    ("arrowdblup", "\u{21D1}"),
    ("arrowdown", "\u{2193}"),
    ("arrowhorizex", "\u{2014}"),
    ("arrowleft", "\u{2190}"),
    ("arrowright", "\u{2192}"),
    ("arrowup", "\u{2191}"),
    ("arrowvertex", "|"),
    ("asuperior", "\u{1D43}"),
    ("braceex", "|"),
    ("braceleftbt", "{"),
    ("braceleftmid", "{"),
    ("bracelefttp", "{"),
    ("bracerightbt", "}"),
    ("bracerightmid", "}"),
    ("bracerighttp", "}"),
    ("bracketleftbt", "["),
    ("bracketleftex", "["),
    ("bracketlefttp", "["),
    ("bracketrightbt", "]"),
    ("bracketrightex", "]"),
    ("bracketrighttp", "]"),
    ("bsuperior", "\u{1D47}"),
    ("carriagereturn", "\u{21B5}"),
    ("centinferior", "\u{00A2}"),
    ("centoldstyle", "\u{00A2}"),
    ("centsuperior", "\u{00A2}"),
    ("circlemultiply", "\u{2297}"),
    ("circleplus", "\u{2295}"),
    ("club", "\u{2663}"),
    ("colonmonetary", "\u{20A1}"),
    ("commainferior", ","),
    ("commasuperior", ","),
    ("copyrightsans", "\u{00A9}"),
    ("copyrightserif", "\u{00A9}"),
    ("diamond", "\u{2666}"),
    ("dollarinferior", "$"),
    ("dollaroldstyle", "$"),
    ("dollarsuperior", "$"),
    ("dotmath", "\u{22C5}"),
    ("dsuperior", "\u{1D48}"),
    ("eightinferior", "\u{2088}"),
    ("eightoldstyle", "8"),
    ("eightsuperior", "\u{2078}"),
    ("element", "\u{2208}"),
    ("emptyset", "\u{2205}"),
    ("equivalence", "\u{2261}"),
    ("esuperior", "\u{1D49}"),
    ("exclamdownsmall", "\u{00A1}"),
    ("exclamsmall", "!"),
    ("figuredash", "\u{2012}"),
    ("fiveeighths", "\u{215D}"),
    ("fiveinferior", "\u{2085}"),
    ("fiveoldstyle", "5"),
    ("fivesuperior", "\u{2075}"),
    ("fourinferior", "\u{2084}"),
    ("fouroldstyle", "4"),
    ("foursuperior", "\u{2074}"),
    ("gradient", "\u{2207}"),
    ("heart", "\u{2665}"),
    ("hypheninferior", "-"),
    ("hyphensuperior", "-"),
    ("integralbt", "\u{2321}"),
    ("integralex", "\u{222B}"),
    ("integraltp", "\u{2320}"),
    ("intersection", "\u{2229}"),
    ("isuperior", "\u{2071}"),
    ("logicaland", "\u{2227}"),
    ("logicalor", "\u{2228}"),
    ("lsuperior", "\u{02E1}"),
    ("minute", "\u{2032}"),
    ("msuperior", "\u{1D50}"),
    ("nineinferior", "\u{2089}"),
    ("nineoldstyle", "9"),
    ("ninesuperior", "\u{2079}"),
    ("notelement", "\u{2209}"),
    ("notsubset", "\u{2284}"),
    ("nsuperior", "\u{207F}"),
    ("onedotenleader", "\u{2024}"),
    ("oneeighth", "\u{215B}"),
    ("onefitted", "1"),
    ("oneinferior", "\u{2081}"),
    ("oneoldstyle", "1"),
    ("onethird", "\u{2153}"),
    ("osuperior", "\u{1D52}"),
    ("parenleftbt", "("),
    ("parenleftex", "("),
    ("parenleftinferior", "\u{208D}"),
    ("parenleftsuperior", "\u{207D}"),
    ("parenlefttp", "("),
    ("parenrightbt", ")"),
    ("parenrightex", ")"),
    ("parenrightinferior", "\u{208E}"),
    ("parenrightsuperior", "\u{207E}"),
    ("parenrighttp", ")"),
    ("periodinferior", "."),
    ("periodsuperior", "."),
    ("perpendicular", "\u{22A5}"),
    ("propersubset", "\u{2282}"),
    ("propersuperset", "\u{2283}"),
    ("proportional", "\u{221D}"),
    ("questiondownsmall", "\u{00BF}"),
    ("questionsmall", "?"),
    ("radicalex", "\u{203E}"),
    ("reflexsubset", "\u{2286}"),
    ("reflexsuperset", "\u{2287}"),
    ("registersans", "\u{00AE}"),
    ("registerserif", "\u{00AE}"),
    ("rsuperior", "\u{02B3}"),
    ("rupiah", "Rp"),
    ("second", "\u{2033}"),
    ("seveneighths", "\u{215E}"),
    ("seveninferior", "\u{2087}"),
    ("sevenoldstyle", "7"),
    ("sevensuperior", "\u{2077}"),
    ("similar", "\u{223C}"),
    ("sixinferior", "\u{2086}"),
    ("sixoldstyle", "6"),
    ("sixsuperior", "\u{2076}"),
    ("spade", "\u{2660}"),
    ("ssuperior", "\u{02E2}"),
    ("therefore", "\u{2234}"),
    ("threeeighths", "\u{215C}"),
    ("threeinferior", "\u{2083}"),
    ("threeoldstyle", "3"),
    ("threequartersemdash", "\u{2014}"),
    ("trademarksans", "\u{2122}"),
    ("trademarkserif", "\u{2122}"),
    ("tsuperior", "\u{1D57}"),
    ("twodotenleader", "\u{2025}"),
    ("twoinferior", "\u{2082}"),
    ("twooldstyle", "2"),
    ("twothirds", "\u{2154}"),
    ("union", "\u{222A}"),
    ("weierstrass", "\u{2118}"),
    ("zeroinferior", "\u{2080}"),
    ("zerooldstyle", "0"),
    ("zerosuperior", "\u{2070}"),
];

/// Unicode for ZapfDingbats glyph names `a1`..=`a206`. Unused slots stay NUL.
const ZAPF_DINGBAT: [char; 207] = [
    '\0', '\u{2701}', '\u{2702}', '\u{2704}', '\u{260E}', '\u{2706}', '\u{271D}', '\u{271E}',
    '\u{271F}', '\u{2720}', '\u{2721}', '\u{261B}', '\u{261E}', '\u{270C}', '\u{270D}', '\u{270E}',
    '\u{270F}', '\u{2711}', '\u{2712}', '\u{2713}', '\u{2714}', '\u{2715}', '\u{2716}', '\u{2717}',
    '\u{2718}', '\u{2719}', '\u{271A}', '\u{271B}', '\u{271C}', '\u{2722}', '\u{2723}', '\u{2724}',
    '\u{2725}', '\u{2726}', '\u{2727}', '\u{2605}', '\u{2729}', '\u{272A}', '\u{272B}', '\u{272C}',
    '\u{272D}', '\u{272E}', '\u{272F}', '\u{2730}', '\u{2731}', '\u{2732}', '\u{2733}', '\u{2734}',
    '\u{2735}', '\u{2736}', '\u{2737}', '\u{2738}', '\u{2739}', '\u{273A}', '\u{273B}', '\u{273C}',
    '\u{273D}', '\u{273E}', '\u{273F}', '\u{2740}', '\u{2741}', '\u{2742}', '\u{2743}', '\u{2744}',
    '\u{2745}', '\u{2746}', '\u{2747}', '\u{2748}', '\u{2749}', '\u{274A}', '\u{274B}', '\u{25CF}',
    '\u{274D}', '\u{25A0}', '\u{274F}', '\u{2751}', '\u{25B2}', '\u{25BC}', '\u{25C6}', '\u{2756}',
    '\0', '\u{25D7}', '\u{2758}', '\u{2759}', '\u{275A}', '\u{276F}', '\u{2771}', '\u{2772}',
    '\u{2773}', '\u{2768}', '\u{2769}', '\u{276C}', '\u{276D}', '\u{276A}', '\u{276B}', '\u{2774}',
    '\u{2775}', '\u{275B}', '\u{275C}', '\u{275D}', '\u{275E}', '\u{2761}', '\u{2762}', '\u{2763}',
    '\u{2764}', '\u{2710}', '\u{2765}', '\u{2766}', '\u{2767}', '\u{2660}', '\u{2665}', '\u{2666}',
    '\u{2663}', '\0', '\0', '\0', '\0', '\u{2709}', '\u{2708}', '\u{2707}', '\u{2460}', '\u{2461}',
    '\u{2462}', '\u{2463}', '\u{2464}', '\u{2465}', '\u{2466}', '\u{2467}', '\u{2468}', '\u{2469}',
    '\u{2776}', '\u{2777}', '\u{2778}', '\u{2779}', '\u{277A}', '\u{277B}', '\u{277C}', '\u{277D}',
    '\u{277E}', '\u{277F}', '\u{2780}', '\u{2781}', '\u{2782}', '\u{2783}', '\u{2784}', '\u{2785}',
    '\u{2786}', '\u{2787}', '\u{2788}', '\u{2789}', '\u{278A}', '\u{278B}', '\u{278C}', '\u{278D}',
    '\u{278E}', '\u{278F}', '\u{2790}', '\u{2791}', '\u{2792}', '\u{2793}', '\u{2794}', '\u{2192}',
    '\u{27A3}', '\u{2194}', '\u{2195}', '\u{2799}', '\u{279B}', '\u{279C}', '\u{279D}', '\u{279E}',
    '\u{279F}', '\u{27A0}', '\u{27A1}', '\u{27A2}', '\u{27A4}', '\u{27A5}', '\u{27A6}', '\u{27A7}',
    '\u{27A8}', '\u{27A9}', '\u{27AB}', '\u{27AD}', '\u{27AF}', '\u{27B2}', '\u{27B3}', '\u{27B5}',
    '\u{27B8}', '\u{27BA}', '\u{27BB}', '\u{27BC}', '\u{27BD}', '\u{27BE}', '\u{279A}', '\u{27AA}',
    '\u{27B6}', '\u{27B9}', '\u{2798}', '\u{27B4}', '\u{27B7}', '\u{27AC}', '\u{27AE}', '\u{27B1}',
    '\u{2703}', '\u{2750}', '\u{2752}', '\u{276E}', '\u{2770}',
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_letters_round_trip() {
        assert_eq!(glyph_to_string("A").as_deref(), Some("A"));
        assert_eq!(glyph_to_string("z").as_deref(), Some("z"));
    }

    #[test]
    fn ligatures_resolve() {
        assert_eq!(glyph_to_string("fi").as_deref(), Some("fi"));
        assert_eq!(glyph_to_string("ffl").as_deref(), Some("ffl"));
    }

    #[test]
    fn expert_and_symbol_names_map_to_sensible_unicode() {
        assert_eq!(glyph_to_string("Asmall").as_deref(), Some("A"));
        assert_eq!(glyph_to_string("oneoldstyle").as_deref(), Some("1"));
        assert_eq!(glyph_to_string("onehalf").as_deref(), Some("\u{00BD}"));
        assert_eq!(glyph_to_string("oneeighth").as_deref(), Some("\u{215B}"));
        assert_eq!(glyph_to_string("infinity").as_deref(), Some("\u{221E}"));
        assert_eq!(glyph_to_string("arrowleft").as_deref(), Some("\u{2190}"));
        assert_eq!(glyph_to_string("parenlefttp").as_deref(), Some("("));
    }

    #[test]
    fn zapf_dingbat_names_map_to_unicode_dingbats() {
        assert_eq!(glyph_to_string("a19").as_deref(), Some("\u{2713}"));
        assert_eq!(glyph_to_string("a71").as_deref(), Some("\u{25CF}"));
        assert_eq!(glyph_to_string("a191").as_deref(), Some("\u{27BE}"));
        assert!(glyph_to_string("a80").is_none());
        assert!(glyph_to_string("a").is_some());
        assert!(glyph_to_string("alpha").is_some());
    }

    #[test]
    fn extra_glyph_table_is_sorted_for_binary_search() {
        for pair in EXTRA_GLYPHS.windows(2) {
            assert!(pair[0].0 < pair[1].0, "{} >= {}", pair[0].0, pair[1].0);
        }
        for (name, text) in EXTRA_GLYPHS {
            assert_eq!(glyph_to_string(name).as_deref(), Some(*text), "{name}");
        }
    }

    #[test]
    fn uni_hex_fallback() {
        // Greek small letter alpha encoded as `uni03B1`.
        assert_eq!(glyph_to_string("uni03B1").as_deref(), Some("α"));
    }

    #[test]
    fn unknown_glyph_returns_none() {
        assert!(glyph_to_string("definitely_not_a_glyph").is_none());
        assert!(glyph_to_string("g152").is_none());
        assert!(glyph_to_string(".notdef").is_none());
        assert!(glyph_to_string("f__i").is_none());
    }

    #[test]
    fn agl_suffixes_and_ligature_components_resolve() {
        assert_eq!(glyph_to_string("a.sc").as_deref(), Some("a"));
        assert_eq!(glyph_to_string("one.oldstyle").as_deref(), Some("1"));
        assert_eq!(glyph_to_string("f_f_i").as_deref(), Some("ffi"));
        assert_eq!(glyph_to_string("T_h.liga").as_deref(), Some("Th"));
        assert_eq!(glyph_to_string("uni0041_B").as_deref(), Some("AB"));
    }

    #[test]
    fn uni_fallback_rejects_invalid_lengths() {
        assert!(glyph_to_string("uni").is_none());
        assert!(glyph_to_string("uni123").is_none()); // 3 hex digits — not a multiple of 4
        assert!(glyph_to_string("uniZZZZ").is_none()); // not hex
                                                       // Surrogate halves are not valid scalar values, so char::from_u32 fails.
        assert!(glyph_to_string("uniD800").is_none());
    }

    #[test]
    fn u_prefix_short_form_resolves() {
        // 4-digit hex form (Latin small letter a) — the `u` (not `uni`) fallback.
        assert_eq!(glyph_to_string("u0061").as_deref(), Some("a"));
        // 5-digit form for code points above U+FFFF (Greek vocalic letter).
        assert_eq!(glyph_to_string("u10300").as_deref(), Some("\u{10300}"));
        // Lengths outside [4, 6] are rejected.
        assert!(glyph_to_string("u123").is_none());
        assert!(glyph_to_string("u1234567").is_none());
        assert!(glyph_to_string("uZZZZ").is_none());
    }

    #[test]
    fn every_named_glyph_resolves() {
        // Touch every arm of the static lookup table so any future addition
        // that forgets to add a mapping fails loudly during testing. The
        // list is in source order to mirror the match.
        let names: &[(&str, &str)] = &[
            ("A", "A"),
            ("B", "B"),
            ("C", "C"),
            ("D", "D"),
            ("E", "E"),
            ("F", "F"),
            ("G", "G"),
            ("H", "H"),
            ("I", "I"),
            ("J", "J"),
            ("K", "K"),
            ("L", "L"),
            ("M", "M"),
            ("N", "N"),
            ("O", "O"),
            ("P", "P"),
            ("Q", "Q"),
            ("R", "R"),
            ("S", "S"),
            ("T", "T"),
            ("U", "U"),
            ("V", "V"),
            ("W", "W"),
            ("X", "X"),
            ("Y", "Y"),
            ("Z", "Z"),
            ("a", "a"),
            ("b", "b"),
            ("c", "c"),
            ("d", "d"),
            ("e", "e"),
            ("f", "f"),
            ("g", "g"),
            ("h", "h"),
            ("i", "i"),
            ("j", "j"),
            ("k", "k"),
            ("l", "l"),
            ("m", "m"),
            ("n", "n"),
            ("o", "o"),
            ("p", "p"),
            ("q", "q"),
            ("r", "r"),
            ("s", "s"),
            ("t", "t"),
            ("u", "u"),
            ("v", "v"),
            ("w", "w"),
            ("x", "x"),
            ("y", "y"),
            ("z", "z"),
            ("zero", "0"),
            ("one", "1"),
            ("two", "2"),
            ("three", "3"),
            ("four", "4"),
            ("five", "5"),
            ("six", "6"),
            ("seven", "7"),
            ("eight", "8"),
            ("nine", "9"),
            ("space", " "),
            ("nbspace", "\u{00A0}"),
            ("nbsp", "\u{00A0}"),
            ("exclam", "!"),
            ("quotedbl", "\""),
            ("numbersign", "#"),
            ("dollar", "$"),
            ("percent", "%"),
            ("ampersand", "&"),
            ("quotesingle", "'"),
            ("quoteright", "\u{2019}"),
            ("quoteleft", "\u{2018}"),
            ("parenleft", "("),
            ("parenright", ")"),
            ("asterisk", "*"),
            ("plus", "+"),
            ("comma", ","),
            ("hyphen", "-"),
            ("minus", "\u{2212}"),
            ("period", "."),
            ("slash", "/"),
            ("colon", ":"),
            ("semicolon", ";"),
            ("less", "<"),
            ("equal", "="),
            ("greater", ">"),
            ("question", "?"),
            ("at", "@"),
            ("bracketleft", "["),
            ("backslash", "\\"),
            ("bracketright", "]"),
            ("asciicircum", "^"),
            ("underscore", "_"),
            ("grave", "`"),
            ("braceleft", "{"),
            ("bar", "|"),
            ("braceright", "}"),
            ("asciitilde", "~"),
            ("exclamdown", "\u{00A1}"),
            ("cent", "\u{00A2}"),
            ("sterling", "\u{00A3}"),
            ("currency", "\u{00A4}"),
            ("yen", "\u{00A5}"),
            ("brokenbar", "\u{00A6}"),
            ("section", "\u{00A7}"),
            ("dieresis", "\u{00A8}"),
            ("copyright", "\u{00A9}"),
            ("ordfeminine", "\u{00AA}"),
            ("guillemotleft", "\u{00AB}"),
            ("logicalnot", "\u{00AC}"),
            ("registered", "\u{00AE}"),
            ("macron", "\u{00AF}"),
            ("degree", "\u{00B0}"),
            ("plusminus", "\u{00B1}"),
            ("twosuperior", "\u{00B2}"),
            ("threesuperior", "\u{00B3}"),
            ("acute", "\u{00B4}"),
            ("mu", "\u{03BC}"),
            ("paragraph", "\u{00B6}"),
            ("periodcentered", "\u{00B7}"),
            ("cedilla", "\u{00B8}"),
            ("onesuperior", "\u{00B9}"),
            ("ordmasculine", "\u{00BA}"),
            ("guillemotright", "\u{00BB}"),
            ("onequarter", "\u{00BC}"),
            ("onehalf", "\u{00BD}"),
            ("threequarters", "\u{00BE}"),
            ("questiondown", "\u{00BF}"),
            ("Agrave", "\u{00C0}"),
            ("Aacute", "\u{00C1}"),
            ("Acircumflex", "\u{00C2}"),
            ("Atilde", "\u{00C3}"),
            ("Adieresis", "\u{00C4}"),
            ("Aring", "\u{00C5}"),
            ("AE", "\u{00C6}"),
            ("Ccedilla", "\u{00C7}"),
            ("Egrave", "\u{00C8}"),
            ("Eacute", "\u{00C9}"),
            ("Ecircumflex", "\u{00CA}"),
            ("Edieresis", "\u{00CB}"),
            ("Igrave", "\u{00CC}"),
            ("Iacute", "\u{00CD}"),
            ("Icircumflex", "\u{00CE}"),
            ("Idieresis", "\u{00CF}"),
            ("Eth", "\u{00D0}"),
            ("Ntilde", "\u{00D1}"),
            ("Ograve", "\u{00D2}"),
            ("Oacute", "\u{00D3}"),
            ("Ocircumflex", "\u{00D4}"),
            ("Otilde", "\u{00D5}"),
            ("Odieresis", "\u{00D6}"),
            ("multiply", "\u{00D7}"),
            ("Oslash", "\u{00D8}"),
            ("Ugrave", "\u{00D9}"),
            ("Uacute", "\u{00DA}"),
            ("Ucircumflex", "\u{00DB}"),
            ("Udieresis", "\u{00DC}"),
            ("Yacute", "\u{00DD}"),
            ("Thorn", "\u{00DE}"),
            ("germandbls", "\u{00DF}"),
            ("agrave", "\u{00E0}"),
            ("aacute", "\u{00E1}"),
            ("acircumflex", "\u{00E2}"),
            ("atilde", "\u{00E3}"),
            ("adieresis", "\u{00E4}"),
            ("aring", "\u{00E5}"),
            ("ae", "\u{00E6}"),
            ("ccedilla", "\u{00E7}"),
            ("egrave", "\u{00E8}"),
            ("eacute", "\u{00E9}"),
            ("ecircumflex", "\u{00EA}"),
            ("edieresis", "\u{00EB}"),
            ("igrave", "\u{00EC}"),
            ("iacute", "\u{00ED}"),
            ("icircumflex", "\u{00EE}"),
            ("idieresis", "\u{00EF}"),
            ("eth", "\u{00F0}"),
            ("ntilde", "\u{00F1}"),
            ("ograve", "\u{00F2}"),
            ("oacute", "\u{00F3}"),
            ("ocircumflex", "\u{00F4}"),
            ("otilde", "\u{00F5}"),
            ("odieresis", "\u{00F6}"),
            ("divide", "\u{00F7}"),
            ("oslash", "\u{00F8}"),
            ("ugrave", "\u{00F9}"),
            ("uacute", "\u{00FA}"),
            ("ucircumflex", "\u{00FB}"),
            ("udieresis", "\u{00FC}"),
            ("yacute", "\u{00FD}"),
            ("thorn", "\u{00FE}"),
            ("ydieresis", "\u{00FF}"),
            ("Ydieresis", "\u{0178}"),
            ("quotedblleft", "\u{201C}"),
            ("quotedblright", "\u{201D}"),
            ("quotesinglbase", "\u{201A}"),
            ("quotedblbase", "\u{201E}"),
            ("endash", "\u{2013}"),
            ("emdash", "\u{2014}"),
            ("ellipsis", "\u{2026}"),
            ("bullet", "\u{2022}"),
            ("dagger", "\u{2020}"),
            ("daggerdbl", "\u{2021}"),
            ("guilsinglleft", "\u{2039}"),
            ("guilsinglright", "\u{203A}"),
            ("perthousand", "\u{2030}"),
            ("trademark", "\u{2122}"),
            ("fraction", "\u{2044}"),
            ("Euro", "\u{20AC}"),
            ("florin", "\u{0192}"),
            ("Scaron", "\u{0160}"),
            ("scaron", "\u{0161}"),
            ("Zcaron", "\u{017D}"),
            ("zcaron", "\u{017E}"),
            ("OE", "\u{0152}"),
            ("oe", "\u{0153}"),
            ("Lslash", "\u{0141}"),
            ("lslash", "\u{0142}"),
            ("circumflex", "\u{02C6}"),
            ("caron", "\u{02C7}"),
            ("tilde", "\u{02DC}"),
            ("breve", "\u{02D8}"),
            ("dotaccent", "\u{02D9}"),
            ("ring", "\u{02DA}"),
            ("hungarumlaut", "\u{02DD}"),
            ("ogonek", "\u{02DB}"),
            ("dotlessi", "\u{0131}"),
            ("fi", "fi"),
            ("fl", "fl"),
            ("ff", "ff"),
            ("ffi", "ffi"),
            ("ffl", "ffl"),
            ("Alpha", "\u{0391}"),
            ("Beta", "\u{0392}"),
            ("Gamma", "\u{0393}"),
            ("Delta", "\u{0394}"),
            ("Epsilon", "\u{0395}"),
            ("Zeta", "\u{0396}"),
            ("Eta", "\u{0397}"),
            ("Theta", "\u{0398}"),
            ("Iota", "\u{0399}"),
            ("Kappa", "\u{039A}"),
            ("Lambda", "\u{039B}"),
            ("Mu", "\u{039C}"),
            ("Nu", "\u{039D}"),
            ("Xi", "\u{039E}"),
            ("Omicron", "\u{039F}"),
            ("Pi", "\u{03A0}"),
            ("Rho", "\u{03A1}"),
            ("Sigma", "\u{03A3}"),
            ("Tau", "\u{03A4}"),
            ("Upsilon", "\u{03A5}"),
            ("Phi", "\u{03A6}"),
            ("Chi", "\u{03A7}"),
            ("Psi", "\u{03A8}"),
            ("Omega", "\u{03A9}"),
            ("alpha", "\u{03B1}"),
            ("beta", "\u{03B2}"),
            ("gamma", "\u{03B3}"),
            ("delta", "\u{03B4}"),
            ("epsilon", "\u{03B5}"),
            ("zeta", "\u{03B6}"),
            ("eta", "\u{03B7}"),
            ("theta", "\u{03B8}"),
            ("iota", "\u{03B9}"),
            ("kappa", "\u{03BA}"),
            ("lambda", "\u{03BB}"),
            ("nu", "\u{03BD}"),
            ("xi", "\u{03BE}"),
            ("omicron", "\u{03BF}"),
            ("pi", "\u{03C0}"),
            ("rho", "\u{03C1}"),
            ("sigma", "\u{03C3}"),
            ("tau", "\u{03C4}"),
            ("upsilon", "\u{03C5}"),
            ("phi", "\u{03C6}"),
            ("chi", "\u{03C7}"),
            ("psi", "\u{03C8}"),
            ("omega", "\u{03C9}"),
            ("theta1", "\u{03D1}"),
            ("phi1", "\u{03D5}"),
            ("omega1", "\u{03D6}"),
            ("sigma1", "\u{03C2}"),
            ("summation", "\u{2211}"),
            ("product", "\u{220F}"),
            ("integral", "\u{222B}"),
            ("partialdiff", "\u{2202}"),
            ("radical", "\u{221A}"),
            ("infinity", "\u{221E}"),
            ("approxequal", "\u{2248}"),
            ("notequal", "\u{2260}"),
            ("lessequal", "\u{2264}"),
            ("greaterequal", "\u{2265}"),
            ("congruent", "\u{2245}"),
            ("existential", "\u{2203}"),
            ("universal", "\u{2200}"),
            ("suchthat", "\u{220B}"),
            ("asteriskmath", "\u{2217}"),
            ("lozenge", "\u{25CA}"),
        ];
        for (name, expected) in names {
            assert_eq!(
                glyph_to_string(name).as_deref(),
                Some(*expected),
                "glyph {name} did not resolve"
            );
        }
    }
}
