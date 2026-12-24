//! The stemmer `greek`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[
    Among("", 0, 25, 0),
    Among("ς", -1, 18, 0),
    Among("Ά", -2, 1, 0),
    Among("Έ", -3, 5, 0),
    Among("Ή", -4, 7, 0),
    Among("Ί", -5, 9, 0),
    Among("ϊ", -6, 7, 0),
    Among("ϋ", -7, 20, 0),
    Among("Ό", -8, 15, 0),
    Among("ό", -9, 15, 0),
    Among("ύ", -10, 20, 0),
    Among("Ύ", -11, 20, 0),
    Among("ώ", -12, 24, 0),
    Among("Ώ", -13, 24, 0),
    Among("ΐ", -14, 7, 0),
    Among("Α", -15, 1, 0),
    Among("Β", -16, 2, 0),
    Among("Γ", -17, 3, 0),
    Among("Δ", -18, 4, 0),
    Among("Ε", -19, 5, 0),
    Among("Ζ", -20, 6, 0),
    Among("Η", -21, 7, 0),
    Among("Θ", -22, 8, 0),
    Among("Ι", -23, 9, 0),
    Among("Κ", -24, 10, 0),
    Among("Λ", -25, 11, 0),
    Among("Μ", -26, 12, 0),
    Among("Ν", -27, 13, 0),
    Among("Ξ", -28, 14, 0),
    Among("Ο", -29, 15, 0),
    Among("Π", -30, 16, 0),
    Among("Ρ", -31, 17, 0),
    Among("Σ", -32, 18, 0),
    Among("Τ", -33, 19, 0),
    Among("Υ", -34, 20, 0),
    Among("Φ", -35, 21, 0),
    Among("Χ", -36, 22, 0),
    Among("Ψ", -37, 23, 0),
    Among("Ω", -38, 24, 0),
    Among("Ϊ", -39, 9, 0),
    Among("Ϋ", -40, 20, 0),
    Among("ά", -41, 1, 0),
    Among("έ", -42, 5, 0),
    Among("ή", -43, 7, 0),
    Among("ί", -44, 9, 0),
    Among("ΰ", -45, 20, 0),
];
static A_1: &[Among] = &[
    Among("καθεστωσ", 0, 10, 0),
    Among("φωσ", 0, 9, 0),
    Among("περασ", 0, 7, 0),
    Among("τερασ", 0, 8, 0),
    Among("κρεασ", 0, 6, 0),
    Among("καθεστωτοσ", 0, 10, 0),
    Among("φωτοσ", 0, 9, 0),
    Among("περατοσ", 0, 7, 0),
    Among("τερατοσ", 0, 8, 0),
    Among("κρεατοσ", 0, 6, 0),
    Among("γεγονοτοσ", 0, 11, 0),
    Among("γεγονοσ", 0, 11, 0),
    Among("φαγιου", 0, 1, 0),
    Among("σκαγιου", 0, 2, 0),
    Among("σογιου", 0, 4, 0),
    Among("τατογιου", 0, 5, 0),
    Among("ολογιου", 0, 3, 0),
    Among("καθεστωτα", 0, 10, 0),
    Among("φωτα", 0, 9, 0),
    Among("περατα", 0, 7, 0),
    Among("τερατα", 0, 8, 0),
    Among("κρεατα", 0, 6, 0),
    Among("γεγονοτα", 0, 11, 0),
    Among("φαγια", 0, 1, 0),
    Among("σκαγια", 0, 2, 0),
    Among("σογια", 0, 4, 0),
    Among("τατογια", 0, 5, 0),
    Among("ολογια", 0, 3, 0),
    Among("περατη", 0, 7, 0),
    Among("καθεστωτων", 0, 10, 0),
    Among("φωτων", 0, 9, 0),
    Among("περατων", 0, 7, 0),
    Among("τερατων", 0, 8, 0),
    Among("κρεατων", 0, 6, 0),
    Among("γεγονοτων", 0, 11, 0),
    Among("φαγιων", 0, 1, 0),
    Among("σκαγιων", 0, 2, 0),
    Among("σογιων", 0, 4, 0),
    Among("τατογιων", 0, 5, 0),
    Among("ολογιων", 0, 3, 0),
];
static A_2: &[Among] = &[
    Among("π", 0, 2, 0),
    Among("ιμπ", -1, 2, 0),
    Among("ρ", 0, 2, 0),
    Among("πρ", -1, 2, 0),
    Among("μπρ", -1, 2, 0),
    Among("αρρ", -3, 2, 0),
    Among("γλυκυρ", -4, 2, 0),
    Among("πολυρ", -5, 2, 0),
    Among("αμπαρ", -6, 2, 0),
    Among("μαρ", -7, 2, 0),
    Among("γκρ", -8, 2, 0),
    Among("πιπερορ", -9, 2, 0),
    Among("βολβορ", -10, 2, 0),
    Among("γλυκορ", -11, 2, 0),
    Among("λου", 0, 2, 0),
    Among("πα", 0, 1, 0),
    Among("ξαναπα", -1, 1, 0),
    Among("επα", -2, 1, 0),
    Among("περιπα", -3, 1, 0),
    Among("αναμπα", -4, 1, 0),
    Among("εμπα", -5, 1, 0),
    Among("β", 0, 2, 0),
    Among("δανε", 0, 1, 0),
    Among("βαθυρι", 0, 2, 0),
    Among("βαρκ", 0, 2, 0),
    Among("μαρκ", 0, 2, 0),
    Among("λ", 0, 2, 0),
    Among("μ", 0, 2, 0),
    Among("κορν", 0, 2, 0),
    Among("αθρο", 0, 1, 0),
    Among("συναθρο", -1, 1, 0),
];
static A_3: &[Among] = &[
    Among("ιζεσ", 0, 1, 0),
    Among("ιζεισ", 0, 1, 0),
    Among("ιζω", 0, 1, 0),
    Among("ιζα", 0, 1, 0),
    Among("ιζατε", 0, 1, 0),
    Among("ιζετε", 0, 1, 0),
    Among("ιζε", 0, 1, 0),
    Among("ιζουμε", 0, 1, 0),
    Among("ιζαμε", 0, 1, 0),
    Among("ιζουνε", 0, 1, 0),
    Among("ιζανε", 0, 1, 0),
    Among("ιζει", 0, 1, 0),
    Among("ιζουν", 0, 1, 0),
    Among("ιζαν", 0, 1, 0),
];
static A_4: &[Among] = &[
    Among("σ", 0, 1, 0),
    Among("χ", 0, 1, 0),
    Among("υψ", 0, 1, 0),
    Among("ζω", 0, 1, 0),
    Among("βι", 0, 1, 0),
    Among("λι", 0, 1, 0),
    Among("αλ", 0, 1, 0),
    Among("εν", 0, 1, 0),
];
static A_5: &[Among] = &[
    Among("ωθηκεσ", 0, 1, 0),
    Among("ωθηκα", 0, 1, 0),
    Among("ωθηκατε", 0, 1, 0),
    Among("ωθηκε", 0, 1, 0),
    Among("ωθηκαμε", 0, 1, 0),
    Among("ωθηκανε", 0, 1, 0),
    Among("ωθηκαν", 0, 1, 0),
];
static A_6: &[Among] = &[
    Among("π", 0, 2, 0),
    Among("λαρ", 0, 2, 0),
    Among("δημοκρατ", 0, 2, 0),
    Among("αφ", 0, 2, 0),
    Among("γιγαντοαφ", -1, 2, 0),
    Among("ξαναπα", 0, 1, 0),
    Among("επα", 0, 1, 0),
    Among("περιπα", 0, 1, 0),
    Among("αναμπα", 0, 1, 0),
    Among("εμπα", 0, 1, 0),
    Among("χαρτοπα", 0, 1, 0),
    Among("εξαρχα", 0, 1, 0),
    Among("πε", 0, 1, 0),
    Among("επε", -1, 1, 0),
    Among("μετεπε", -1, 1, 0),
    Among("εσε", 0, 1, 0),
    Among("γε", 0, 2, 0),
    Among("γκε", 0, 2, 0),
    Among("κλε", 0, 1, 0),
    Among("εσωκλε", -1, 1, 0),
    Among("εκλε", -2, 1, 0),
    Among("απεκλε", -1, 1, 0),
    Among("αποκλε", -4, 1, 0),
    Among("δανε", 0, 1, 0),
    Among("γκ", 0, 2, 0),
    Among("μ", 0, 2, 0),
    Among("πουκαμ", -1, 2, 0),
    Among("κομ", -2, 2, 0),
    Among("αν", 0, 2, 0),
    Among("αθρο", 0, 1, 0),
    Among("συναθρο", -1, 1, 0),
    Among("ολο", 0, 2, 0),
];
static A_7: &[Among] = &[
    Among("ισεσ", 0, 1, 0),
    Among("ισα", 0, 1, 0),
    Among("ισε", 0, 1, 0),
    Among("ισατε", 0, 1, 0),
    Among("ισαμε", 0, 1, 0),
    Among("ισανε", 0, 1, 0),
    Among("ισαν", 0, 1, 0),
];
static A_8: &[Among] = &[
    Among("ξαναπα", 0, 1, 0),
    Among("επα", 0, 1, 0),
    Among("περιπα", 0, 1, 0),
    Among("αναμπα", 0, 1, 0),
    Among("εμπα", 0, 1, 0),
    Among("χαρτοπα", 0, 1, 0),
    Among("εξαρχα", 0, 1, 0),
    Among("πε", 0, 1, 0),
    Among("επε", -1, 1, 0),
    Among("μετεπε", -1, 1, 0),
    Among("εσε", 0, 1, 0),
    Among("κλε", 0, 1, 0),
    Among("εσωκλε", -1, 1, 0),
    Among("εκλε", -2, 1, 0),
    Among("απεκλε", -1, 1, 0),
    Among("αποκλε", -4, 1, 0),
    Among("δανε", 0, 1, 0),
    Among("αθρο", 0, 1, 0),
    Among("συναθρο", -1, 1, 0),
];
static A_9: &[Among] = &[
    Among("ισεισ", 0, 1, 0),
    Among("ισω", 0, 1, 0),
    Among("ισετε", 0, 1, 0),
    Among("ισουμε", 0, 1, 0),
    Among("ισουνε", 0, 1, 0),
    Among("ισει", 0, 1, 0),
    Among("ισουν", 0, 1, 0),
];
static A_10: &[Among] = &[
    Among("π", 0, 2, 0),
    Among("ευπ", -1, 2, 0),
    Among("απ", -2, 2, 0),
    Among("εμπ", -3, 2, 0),
    Among("γυρ", 0, 2, 0),
    Among("χρ", 0, 2, 0),
    Among("χωρ", 0, 2, 0),
    Among("αρ", 0, 2, 0),
    Among("αορ", 0, 2, 0),
    Among("χτ", 0, 2, 0),
    Among("αχτ", -1, 2, 0),
    Among("κτ", 0, 2, 0),
    Among("ακτ", -1, 2, 0),
    Among("σχ", 0, 2, 0),
    Among("ασχ", -1, 2, 0),
    Among("ταχ", 0, 2, 0),
    Among("υψ", 0, 2, 0),
    Among("ατα", 0, 2, 0),
    Among("φα", 0, 2, 0),
    Among("ηφα", -1, 2, 0),
    Among("λυγ", 0, 2, 0),
    Among("μεγ", 0, 2, 0),
    Among("ηδ", 0, 2, 0),
    Among("σε", 0, 1, 0),
    Among("ασε", -1, 1, 0),
    Among("πλε", 0, 1, 0),
    Among("κλε", 0, 1, 0),
    Among("εσωκλε", -1, 1, 0),
    Among("δανε", 0, 1, 0),
    Among("εχθ", 0, 2, 0),
    Among("καθ", 0, 2, 0),
    Among("σκ", 0, 2, 0),
    Among("κακ", 0, 2, 0),
    Among("μακ", 0, 2, 0),
    Among("κυλ", 0, 2, 0),
    Among("φιλ", 0, 2, 0),
    Among("μ", 0, 2, 0),
    Among("γεμ", -1, 2, 0),
    Among("αχν", 0, 2, 0),
    Among("συναθρο", 0, 1, 0),
];
static A_11: &[Among] = &[
    Among("ιστουσ", 0, 1, 0),
    Among("ιστεσ", 0, 1, 0),
    Among("ιστησ", 0, 1, 0),
    Among("ιστοσ", 0, 1, 0),
    Among("ιστου", 0, 1, 0),
    Among("ιστα", 0, 1, 0),
    Among("ιστε", 0, 1, 0),
    Among("ιστη", 0, 1, 0),
    Among("ιστοι", 0, 1, 0),
    Among("ιστων", 0, 1, 0),
    Among("ιστο", 0, 1, 0),
];
static A_12: &[Among] = &[
    Among("σε", 0, 1, 0),
    Among("μετασε", -1, 1, 0),
    Among("μικροσε", -2, 1, 0),
    Among("εγκλε", 0, 1, 0),
    Among("αποκλε", 0, 1, 0),
    Among("δανε", 0, 2, 0),
    Among("αντιδανε", -1, 2, 0),
];
static A_13: &[Among] = &[
    Among("τοπικ", 0, 7, 0),
    Among("σκεπτικ", 0, 6, 0),
    Among("γνωστικ", 0, 3, 0),
    Among("αγνωστικ", -1, 1, 0),
    Among("εκλεκτικ", 0, 5, 0),
    Among("ατομικ", 0, 2, 0),
    Among("εθνικ", 0, 4, 0),
    Among("θεατριν", 0, 10, 0),
    Among("αλεξανδριν", 0, 8, 0),
    Among("βυζαντιν", 0, 9, 0),
];
static A_14: &[Among] = &[
    Among("ισμουσ", 0, 1, 0),
    Among("ισμοσ", 0, 1, 0),
    Among("ισμου", 0, 1, 0),
    Among("ισμοι", 0, 1, 0),
    Among("ισμων", 0, 1, 0),
    Among("ισμο", 0, 1, 0),
];
static A_15: &[Among] = &[Among("σ", 0, 1, 0), Among("χ", 0, 1, 0)];
static A_16: &[Among] = &[
    Among("αρακια", 0, 1, 0),
    Among("ουδακια", 0, 1, 0),
    Among("αρακι", 0, 1, 0),
    Among("ουδακι", 0, 1, 0),
];
static A_17: &[Among] = &[
    Among("π", 0, 2, 0),
    Among("κατραπ", -1, 1, 0),
    Among("ρ", 0, 1, 0),
    Among("βρ", -1, 1, 0),
    Among("λαβρ", -1, 1, 0),
    Among("αμβρ", -2, 1, 0),
    Among("πατερ", -4, 2, 0),
    Among("μερ", -5, 1, 0),
    Among("ανθρ", -6, 1, 0),
    Among("κορ", -7, 1, 0),
    Among("σ", 0, 1, 0),
    Among("ναγκασ", -1, 1, 0),
    Among("τοσ", -2, 2, 0),
    Among("μουστ", 0, 1, 0),
    Among("ρυ", 0, 1, 0),
    Among("φ", 0, 1, 0),
    Among("σφ", -1, 1, 0),
    Among("αλισφ", -1, 1, 0),
    Among("νυφ", -3, 2, 0),
    Among("χ", 0, 1, 0),
    Among("β", 0, 2, 0),
    Among("βαμβ", -1, 1, 0),
    Among("σλοβ", -2, 1, 0),
    Among("τσεχοσλοβ", -1, 1, 0),
    Among("καρδ", 0, 2, 0),
    Among("ζ", 0, 2, 0),
    Among("τζ", -1, 1, 0),
    Among("κ", 0, 1, 0),
    Among("σκ", -1, 1, 0),
    Among("καπακ", -2, 1, 0),
    Among("σοκ", -3, 1, 0),
    Among("πλ", 0, 1, 0),
    Among("φυλ", 0, 1, 0),
    Among("λουλ", 0, 1, 0),
    Among("βαλ", 0, 2, 0),
    Among("μαλ", 0, 1, 0),
    Among("γλ", 0, 2, 0),
    Among("τριπολ", 0, 2, 0),
    Among("φαρμ", 0, 1, 0),
    Among("καιμ", 0, 1, 0),
    Among("κλιμ", 0, 1, 0),
    Among("μακρυν", 0, 2, 0),
    Among("σπαν", 0, 1, 0),
    Among("γιαν", 0, 2, 0),
    Among("ηγουμεν", 0, 2, 0),
    Among("κον", 0, 1, 0),
];
static A_18: &[Among] = &[
    Among("ιτσασ", 0, 1, 0),
    Among("ιτσεσ", 0, 1, 0),
    Among("ιτσα", 0, 1, 0),
    Among("ακια", 0, 1, 0),
    Among("αρακια", -1, 1, 0),
    Among("ακι", 0, 1, 0),
    Among("αρακι", -1, 1, 0),
    Among("ιτσων", 0, 1, 0),
];
static A_19: &[Among] =
    &[Among("ιρ", 0, 1, 0), Among("ψαλ", 0, 1, 0), Among("αιφν", 0, 1, 0), Among("ολο", 0, 1, 0)];
static A_20: &[Among] = &[Among("ε", 0, 1, 0), Among("παιχν", 0, 1, 0)];
static A_21: &[Among] = &[Among("ιδια", 0, 1, 0), Among("ιδιων", 0, 1, 0), Among("ιδιο", 0, 1, 0)];
static A_22: &[Among] = &[
    Among("ρ", 0, 1, 0),
    Among("ιβ", 0, 1, 0),
    Among("δ", 0, 1, 0),
    Among("λυκ", 0, 1, 0),
    Among("φραγκ", 0, 1, 0),
    Among("οβελ", 0, 1, 0),
    Among("μην", 0, 1, 0),
];
static A_23: &[Among] = &[
    Among("ισκοσ", 0, 1, 0),
    Among("ισκου", 0, 1, 0),
    Among("ισκε", 0, 1, 0),
    Among("ισκο", 0, 1, 0),
];
static A_24: &[Among] = &[Among("αδεσ", 0, 1, 0), Among("αδων", 0, 1, 0)];
static A_25: &[Among] = &[
    Among("μπαμπ", 0, -1, 0),
    Among("κυρ", 0, -1, 0),
    Among("πατερ", 0, -1, 0),
    Among("πεθερ", 0, -1, 0),
    Among("νταντ", 0, -1, 0),
    Among("γιαγι", 0, -1, 0),
    Among("θει", 0, -1, 0),
    Among("οκ", 0, -1, 0),
    Among("μαμ", 0, -1, 0),
    Among("μαν", 0, -1, 0),
];
static A_26: &[Among] = &[Among("εδεσ", 0, 1, 0), Among("εδων", 0, 1, 0)];
static A_27: &[Among] = &[
    Among("κρασπ", 0, 1, 0),
    Among("υπ", 0, 1, 0),
    Among("δαπ", 0, 1, 0),
    Among("γηπ", 0, 1, 0),
    Among("ιπ", 0, 1, 0),
    Among("εμπ", 0, 1, 0),
    Among("οπ", 0, 1, 0),
    Among("μιλ", 0, 1, 0),
];
static A_28: &[Among] = &[Among("ουδεσ", 0, 1, 0), Among("ουδων", 0, 1, 0)];
static A_29: &[Among] = &[
    Among("σπ", 0, 1, 0),
    Among("φρ", 0, 1, 0),
    Among("σ", 0, 1, 0),
    Among("λιχ", 0, 1, 0),
    Among("τραγ", 0, 1, 0),
    Among("φε", 0, 1, 0),
    Among("αρκ", 0, 1, 0),
    Among("σκ", 0, 1, 0),
    Among("καλιακ", 0, 1, 0),
    Among("λουλ", 0, 1, 0),
    Among("φλ", 0, 1, 0),
    Among("πεταλ", 0, 1, 0),
    Among("βελ", 0, 1, 0),
    Among("χν", 0, 1, 0),
    Among("πλεξ", 0, 1, 0),
];
static A_30: &[Among] = &[Among("εωσ", 0, 1, 0), Among("εων", 0, 1, 0)];
static A_31: &[Among] = &[
    Among("π", 0, 1, 0),
    Among("παρ", 0, 1, 0),
    Among("δ", 0, 1, 0),
    Among("ιδ", -1, 1, 0),
    Among("θ", 0, 1, 0),
    Among("γαλ", 0, 1, 0),
    Among("ελ", 0, 1, 0),
    Among("ν", 0, 1, 0),
];
static A_32: &[Among] = &[Among("ιου", 0, 1, 0), Among("ια", 0, 1, 0), Among("ιων", 0, 1, 0)];
static A_33: &[Among] =
    &[Among("ικου", 0, 1, 0), Among("ικα", 0, 1, 0), Among("ικων", 0, 1, 0), Among("ικο", 0, 1, 0)];
static A_34: &[Among] = &[
    Among("καλπ", 0, 1, 0),
    Among("γερ", 0, 1, 0),
    Among("πλιατσ", 0, 1, 0),
    Among("πετσ", 0, 1, 0),
    Among("πιτσ", 0, 1, 0),
    Among("φυσ", 0, 1, 0),
    Among("χασ", 0, 1, 0),
    Among("μποσ", 0, 1, 0),
    Among("σερτ", 0, 1, 0),
    Among("μπαγιατ", 0, 1, 0),
    Among("νιτ", 0, 1, 0),
    Among("πικαντ", 0, 1, 0),
    Among("εξωδ", 0, 1, 0),
    Among("αδ", 0, 1, 0),
    Among("καταδ", -1, 1, 0),
    Among("συναδ", -2, 1, 0),
    Among("αντιδ", 0, 1, 0),
    Among("ενδ", 0, 1, 0),
    Among("υποδ", 0, 1, 0),
    Among("πρωτοδ", 0, 1, 0),
    Among("φυλοδ", 0, 1, 0),
    Among("ηθ", 0, 1, 0),
    Among("ανηθ", -1, 1, 0),
    Among("ξικ", 0, 1, 0),
    Among("μουλ", 0, 1, 0),
    Among("αλ", 0, 1, 0),
    Among("αμμοχαλ", -1, 1, 0),
    Among("συνομηλ", 0, 1, 0),
    Among("μπολ", 0, 1, 0),
    Among("βρωμ", 0, 1, 0),
    Among("τσαμ", 0, 1, 0),
    Among("μπαν", 0, 1, 0),
    Among("αμαν", 0, 1, 0),
    Among("καλλιν", 0, 1, 0),
    Among("ποστελν", 0, 1, 0),
    Among("φιλον", 0, 1, 0),
];
static A_35: &[Among] = &[
    Among("ουσαμε", 0, 1, 0),
    Among("ησαμε", 0, 1, 0),
    Among("αγαμε", 0, 1, 0),
    Among("ηκαμε", 0, 1, 0),
    Among("ηθηκαμε", -1, 1, 0),
];
static A_36: &[Among] = &[
    Among("αναπ", 0, 1, 0),
    Among("πικρ", 0, 1, 0),
    Among("αποστ", 0, 1, 0),
    Among("ποτ", 0, 1, 0),
    Among("χ", 0, 1, 0),
    Among("σιχ", -1, 1, 0),
    Among("βουβ", 0, 1, 0),
    Among("πεθ", 0, 1, 0),
    Among("ξεθ", 0, 1, 0),
    Among("αποθ", 0, 1, 0),
    Among("αποκ", 0, 1, 0),
    Among("ουλ", 0, 1, 0),
];
static A_37: &[Among] = &[Among("τρ", 0, 1, 0), Among("τσ", 0, 1, 0)];
static A_38: &[Among] = &[
    Among("ουσανε", 0, 1, 0),
    Among("ησανε", 0, 1, 0),
    Among("ουντανε", 0, 1, 0),
    Among("ιουντανε", -1, 1, 0),
    Among("οντανε", 0, 1, 0),
    Among("ιοντανε", -1, 1, 0),
    Among("οτανε", 0, 1, 0),
    Among("ιοτανε", -1, 1, 0),
    Among("αγανε", 0, 1, 0),
    Among("ηκανε", 0, 1, 0),
    Among("ηθηκανε", -1, 1, 0),
];
static A_39: &[Among] = &[
    Among("π", 0, 1, 0),
    Among("σπ", -1, 1, 0),
    Among("πολυδαπ", -2, 1, 0),
    Among("αδαπ", -3, 1, 0),
    Among("χαμηλοδαπ", -4, 1, 0),
    Among("τσοπ", -5, 1, 0),
    Among("κοπ", -6, 1, 0),
    Among("υποκοπ", -1, 1, 0),
    Among("περιτρ", 0, 1, 0),
    Among("ουρ", 0, 1, 0),
    Among("ερ", 0, 1, 0),
    Among("βετερ", -1, 1, 0),
    Among("γερ", -2, 1, 0),
    Among("λουθηρ", 0, 1, 0),
    Among("κορμορ", 0, 1, 0),
    Among("σ", 0, 1, 0),
    Among("σαρακατσ", -1, 1, 0),
    Among("θυσ", -2, 1, 0),
    Among("βασ", -3, 1, 0),
    Among("πολισ", -4, 1, 0),
    Among("καστ", 0, 1, 0),
    Among("διατ", 0, 1, 0),
    Among("πλατ", 0, 1, 0),
    Among("τσαρλατ", 0, 1, 0),
    Among("τετ", 0, 1, 0),
    Among("πουριτ", 0, 1, 0),
    Among("σουλτ", 0, 1, 0),
    Among("ζωντ", 0, 1, 0),
    Among("μαιντ", 0, 1, 0),
    Among("φ", 0, 1, 0),
    Among("πενταρφ", -1, 1, 0),
    Among("κοιλαρφ", -2, 1, 0),
    Among("ορφ", -3, 1, 0),
    Among("διαφ", -4, 1, 0),
    Among("στεφ", -5, 1, 0),
    Among("φωτοστεφ", -1, 1, 0),
    Among("περηφ", -7, 1, 0),
    Among("υπερηφ", -1, 1, 0),
    Among("χ", 0, 1, 0),
    Among("πολυμηχ", -1, 1, 0),
    Among("αμηχ", -2, 1, 0),
    Among("βιομηχ", -3, 1, 0),
    Among("μικροβιομηχ", -1, 1, 0),
    Among("μεγλοβιομηχ", -2, 1, 0),
    Among("καπνοβιομηχ", -3, 1, 0),
    Among("λιχ", -7, 1, 0),
    Among("ταβ", 0, 1, 0),
    Among("νταβ", -1, 1, 0),
    Among("ψηλοταβ", -2, 1, 0),
    Among("λιβ", 0, 1, 0),
    Among("κλιβ", -1, 1, 0),
    Among("ξηροκλιβ", -1, 1, 0),
    Among("γ", 0, 1, 0),
    Among("ανοργ", -1, 1, 0),
    Among("ενοργ", -2, 1, 0),
    Among("αγ", -3, 1, 0),
    Among("τραγ", -1, 1, 0),
    Among("τσαγ", -2, 1, 0),
    Among("τσιγγ", -6, 1, 0),
    Among("ατσιγγ", -1, 1, 0),
    Among("αθιγγ", -8, 1, 0),
    Among("στεγ", -9, 1, 0),
    Among("απηγ", -10, 1, 0),
    Among("σιγ", -11, 1, 0),
    Among("καλπουζ", 0, 1, 0),
    Among("θ", 0, 1, 0),
    Among("μωαμεθ", -1, 1, 0),
    Among("πιθ", -2, 1, 0),
    Among("απιθ", -1, 1, 0),
    Among("βασκ", 0, 1, 0),
    Among("βραχυκ", 0, 1, 0),
    Among("δεκ", 0, 1, 0),
    Among("πελεκ", 0, 1, 0),
    Among("ικ", 0, 1, 0),
    Among("ανικ", -1, 1, 0),
    Among("βουλκ", 0, 1, 0),
    Among("πλ", 0, 1, 0),
    Among("διπλ", -1, 1, 0),
    Among("ψυχοπλ", -2, 1, 0),
    Among("λαοπλ", -3, 1, 0),
    Among("ουλ", 0, 1, 0),
    Among("γαλ", 0, 1, 0),
    Among("βαθυγαλ", -1, 1, 0),
    Among("καταγαλ", -2, 1, 0),
    Among("ολογαλ", -3, 1, 0),
    Among("καστελ", 0, 1, 0),
    Among("μελ", 0, 1, 0),
    Among("πορτολ", 0, 1, 0),
    Among("μ", 0, 1, 0),
    Among("δραδουμ", -1, 1, 0),
    Among("βραχμ", -2, 1, 0),
    Among("ολιγοδαμ", -3, 1, 0),
    Among("μουσουλμ", -4, 1, 0),
    Among("ν", 0, 1, 0),
    Among("αμερικαν", -1, 1, 0),
];
static A_40: &[Among] = &[
    Among("πυρ", 0, 1, 0),
    Among("ευρ", 0, 1, 0),
    Among("χωρ", 0, 1, 0),
    Among("βαρ", 0, 1, 0),
    Among("βρ", 0, 1, 0),
    Among("αιρ", 0, 1, 0),
    Among("φορ", 0, 1, 0),
    Among("νετ", 0, 1, 0),
    Among("σχ", 0, 1, 0),
    Among("συνδ", 0, 1, 0),
    Among("ενδ", 0, 1, 0),
    Among("οδ", 0, 1, 0),
    Among("υπερθ", 0, 1, 0),
    Among("σθ", 0, 1, 0),
    Among("ευθ", 0, 1, 0),
    Among("ραθ", 0, 1, 0),
    Among("ταθ", 0, 1, 0),
    Among("διαθ", 0, 1, 0),
    Among("καθ", 0, 1, 0),
    Among("τιθ", 0, 1, 0),
    Among("εκθ", 0, 1, 0),
    Among("συνθ", 0, 1, 0),
    Among("ενθ", 0, 1, 0),
    Among("ροθ", 0, 1, 0),
    Among("αρκ", 0, 1, 0),
    Among("ωφελ", 0, 1, 0),
    Among("βολ", 0, 1, 0),
    Among("συν", 0, 1, 0),
    Among("αιν", 0, 1, 0),
    Among("πον", 0, 1, 0),
    Among("ρον", 0, 1, 0),
];
static A_41: &[Among] = &[
    Among("σερπ", 0, 1, 0),
    Among("κοπ", 0, 1, 0),
    Among("θαρρ", 0, 1, 0),
    Among("ντρ", 0, 1, 0),
    Among("αβαρ", 0, 1, 0),
    Among("εναρ", 0, 1, 0),
    Among("αβρ", 0, 1, 0),
    Among("μπορ", 0, 1, 0),
    Among("υ", 0, 1, 0),
    Among("συρφ", 0, 1, 0),
    Among("νιφ", 0, 1, 0),
    Among("παγ", 0, 1, 0),
    Among("δ", 0, 1, 0),
    Among("αδ", -1, 1, 0),
    Among("θ", 0, 1, 0),
    Among("αθ", -1, 1, 0),
    Among("σκ", 0, 1, 0),
    Among("τοκ", 0, 1, 0),
    Among("απλ", 0, 1, 0),
    Among("παρακαλ", 0, 1, 0),
    Among("σκελ", 0, 1, 0),
    Among("εμ", 0, 1, 0),
    Among("αν", 0, 1, 0),
    Among("βεν", 0, 1, 0),
    Among("βαρον", 0, 1, 0),
];
static A_42: &[Among] = &[Among("ωντασ", 0, 1, 0), Among("οντασ", 0, 1, 0)];
static A_43: &[Among] = &[Among("ομαστε", 0, 1, 0), Among("ιομαστε", -1, 1, 0)];
static A_44: &[Among] = &[
    Among("π", 0, 1, 0),
    Among("απ", -1, 1, 0),
    Among("ακαταπ", -1, 1, 0),
    Among("συμπ", -3, 1, 0),
    Among("ασυμπ", -1, 1, 0),
    Among("αμεταμφ", 0, 1, 0),
];
static A_45: &[Among] = &[
    Among("αρ", 0, 1, 0),
    Among("νισ", 0, 1, 0),
    Among("ζ", 0, 1, 0),
    Among("αλ", 0, 1, 0),
    Among("παρακαλ", -1, 1, 0),
    Among("εκτελ", 0, 1, 0),
    Among("μ", 0, 1, 0),
    Among("ξ", 0, 1, 0),
    Among("προ", 0, 1, 0),
];
static A_46: &[Among] =
    &[Among("ηθηκεσ", 0, 1, 0), Among("ηθηκα", 0, 1, 0), Among("ηθηκε", 0, 1, 0)];
static A_47: &[Among] = &[
    Among("σφ", 0, 1, 0),
    Among("ναρθ", 0, 1, 0),
    Among("πιθ", 0, 1, 0),
    Among("οθ", 0, 1, 0),
    Among("σκουλ", 0, 1, 0),
    Among("σκωλ", 0, 1, 0),
];
static A_48: &[Among] = &[
    Among("θ", 0, 1, 0),
    Among("προσθ", -1, 1, 0),
    Among("παρακαταθ", -2, 1, 0),
    Among("διαθ", -3, 1, 0),
    Among("συνθ", -4, 1, 0),
];
static A_49: &[Among] = &[Among("ηκεσ", 0, 1, 0), Among("ηκα", 0, 1, 0), Among("ηκε", 0, 1, 0)];
static A_50: &[Among] = &[
    Among("βλεπ", 0, 1, 0),
    Among("ποδαρ", 0, 1, 0),
    Among("πρωτ", 0, 1, 0),
    Among("κυματ", 0, 1, 0),
    Among("πανταχ", 0, 1, 0),
    Among("λαχ", 0, 1, 0),
    Among("φαγ", 0, 1, 0),
    Among("ληγ", 0, 1, 0),
    Among("φρυδ", 0, 1, 0),
    Among("μαντιλ", 0, 1, 0),
    Among("μαλλ", 0, 1, 0),
    Among("ομ", 0, 1, 0),
];
static A_51: &[Among] = &[
    Among("εκλιπ", 0, 1, 0),
    Among("ρ", 0, 1, 0),
    Among("αναρρ", -1, 1, 0),
    Among("ενδιαφερ", -2, 1, 0),
    Among("πατ", 0, 1, 0),
    Among("καθαρευ", 0, 1, 0),
    Among("δευτερευ", 0, 1, 0),
    Among("λεχ", 0, 1, 0),
    Among("τσα", 0, 1, 0),
    Among("χαδ", 0, 1, 0),
    Among("μεδ", 0, 1, 0),
    Among("λαμπιδ", 0, 1, 0),
    Among("δε", 0, 1, 0),
    Among("πλε", 0, 1, 0),
    Among("μεσαζ", 0, 1, 0),
    Among("δεσποζ", 0, 1, 0),
    Among("αιθ", 0, 1, 0),
    Among("φαρμακ", 0, 1, 0),
    Among("αγκ", 0, 1, 0),
    Among("ανηκ", 0, 1, 0),
    Among("λ", 0, 1, 0),
    Among("μ", 0, 1, 0),
    Among("αμ", -1, 1, 0),
    Among("βρομ", -2, 1, 0),
    Among("υποτειν", 0, 1, 0),
];
static A_52: &[Among] = &[Among("ουσεσ", 0, 1, 0), Among("ουσα", 0, 1, 0), Among("ουσε", 0, 1, 0)];
static A_53: &[Among] = &[
    Among("ρπ", 0, 1, 0),
    Among("πρ", 0, 1, 0),
    Among("φρ", 0, 1, 0),
    Among("χορτ", 0, 1, 0),
    Among("σφ", 0, 1, 0),
    Among("οφ", 0, 1, 0),
    Among("ψοφ", -1, -1, 0),
    Among("λοχ", 0, 1, 0),
    Among("ναυλοχ", -1, -1, 0),
    Among("πελ", 0, 1, 0),
    Among("λλ", 0, 1, 0),
    Among("σμην", 0, 1, 0),
];
static A_54: &[Among] = &[
    Among("π", 0, 1, 0),
    Among("ασπ", -1, 1, 0),
    Among("ανυπ", -2, 1, 0),
    Among("αρτιπ", -3, 1, 0),
    Among("αειπ", -4, 1, 0),
    Among("συμπ", -5, 1, 0),
    Among("προσωποπ", -6, 1, 0),
    Among("σιδηροπ", -7, 1, 0),
    Among("δροσοπ", -8, 1, 0),
    Among("νεοπ", -9, 1, 0),
    Among("κροκαλοπ", -10, 1, 0),
    Among("ολοπ", -11, 1, 0),
    Among("ρ", 0, 1, 0),
    Among("τρ", -1, 1, 0),
    Among("ουρ", -2, 1, 0),
    Among("ασπαρ", -3, 1, 0),
    Among("χαρ", -4, 1, 0),
    Among("αχαρ", -1, 1, 0),
    Among("απερ", -6, 1, 0),
    Among("τ", 0, 1, 0),
    Among("ανυστ", -1, 1, 0),
    Among("αβαστ", -2, 1, 0),
    Among("προστ", -3, 1, 0),
    Among("αιμοστ", -4, 1, 0),
    Among("διατ", -5, 1, 0),
    Among("επιτ", -6, 1, 0),
    Among("συντ", -7, 1, 0),
    Among("υποτ", -8, 1, 0),
    Among("αποτ", -9, 1, 0),
    Among("ομοτ", -10, 1, 0),
    Among("νομοτ", -1, 1, 0),
    Among("ναυ", 0, 1, 0),
    Among("πολυφ", 0, 1, 0),
    Among("αφ", 0, 1, 0),
    Among("ξεφ", 0, 1, 0),
    Among("αδηφ", 0, 1, 0),
    Among("παμφ", 0, 1, 0),
    Among("αμαλλι", 0, 1, 0),
    Among("λ", 0, 1, 0),
    Among("αμαλ", -1, 1, 0),
    Among("μ", 0, 1, 0),
    Among("ουλαμ", -1, 1, 0),
    Among("εν", 0, 1, 0),
    Among("δερβεν", -1, 1, 0),
];
static A_55: &[Among] = &[Among("αγεσ", 0, 1, 0), Among("αγα", 0, 1, 0), Among("αγε", 0, 1, 0)];
static A_56: &[Among] = &[Among("ησου", 0, 1, 0), Among("ησα", 0, 1, 0), Among("ησε", 0, 1, 0)];
static A_57: &[Among] = &[
    Among("ν", 0, 1, 0),
    Among("επταν", -1, 1, 0),
    Among("δωδεκαν", -2, 1, 0),
    Among("χερσον", -3, 1, 0),
    Among("μεγαλον", -4, 1, 0),
    Among("ερημον", -5, 1, 0),
];
static A_58: &[Among] = &[
    Among("χρ", 0, 1, 0),
    Among("δυσχρ", -1, 1, 0),
    Among("ευχρ", -2, 1, 0),
    Among("αχρ", -3, 1, 0),
    Among("κοινοχρ", -4, 1, 0),
    Among("παλιμψ", 0, 1, 0),
    Among("σβ", 0, 1, 0),
    Among("ασβ", -1, 1, 0),
    Among("απλ", 0, 1, 0),
    Among("αειμν", 0, 1, 0),
];
static A_59: &[Among] =
    &[Among("ουνε", 0, 1, 0), Among("ησουνε", -1, 1, 0), Among("ηθουνε", -2, 1, 0)];
static A_60: &[Among] = &[
    Among("ρ", 0, 1, 0),
    Among("στραβομουτσ", 0, 1, 0),
    Among("κακομουτσ", 0, 1, 0),
    Among("σπι", 0, 1, 0),
    Among("ν", 0, 1, 0),
    Among("εξων", -1, 1, 0),
];
static A_61: &[Among] =
    &[Among("ουμε", 0, 1, 0), Among("ησουμε", -1, 1, 0), Among("ηθουμε", -2, 1, 0)];
static A_62: &[Among] = &[
    Among("ασουσ", 0, 1, 0),
    Among("παρασουσ", -1, 1, 0),
    Among("αλλοσουσ", 0, 1, 0),
    Among("φ", 0, 1, 0),
    Among("χ", 0, 1, 0),
    Among("αζ", 0, 1, 0),
    Among("ωριοπλ", 0, 1, 0),
];
static A_63: &[Among] = &[Among("ματοσ", 0, 1, 0), Among("ματα", 0, 1, 0), Among("ματων", 0, 1, 0)];
static A_64: &[Among] = &[
    Among("υσ", 0, 1, 0),
    Among("ουσ", -1, 1, 0),
    Among("ασ", 0, 1, 0),
    Among("εσ", 0, 1, 0),
    Among("ησεσ", -1, 1, 0),
    Among("ηδεσ", -2, 1, 0),
    Among("ησ", 0, 1, 0),
    Among("εισ", 0, 1, 0),
    Among("ηθεισ", -1, 1, 0),
    Among("οσ", 0, 1, 0),
    Among("υ", 0, 1, 0),
    Among("ου", -1, 1, 0),
    Among("ω", 0, 1, 0),
    Among("ησω", -1, 1, 0),
    Among("αω", -2, 1, 0),
    Among("ηθω", -3, 1, 0),
    Among("α", 0, 1, 0),
    Among("ιουμα", -1, 1, 0),
    Among("οσουνα", -2, 1, 0),
    Among("ιοσουνα", -1, 1, 0),
    Among("ομουνα", -4, 1, 0),
    Among("ιομουνα", -1, 1, 0),
    Among("ε", 0, 1, 0),
    Among("ιεσαστε", -1, 1, 0),
    Among("οσαστε", -2, 1, 0),
    Among("ιοσαστε", -1, 1, 0),
    Among("ουμαστε", -4, 1, 0),
    Among("ιουμαστε", -1, 1, 0),
    Among("ιεμαστε", -6, 1, 0),
    Among("ουσατε", -7, 1, 0),
    Among("ησατε", -8, 1, 0),
    Among("αγατε", -9, 1, 0),
    Among("ηκατε", -10, 1, 0),
    Among("ηθηκατε", -1, 1, 0),
    Among("ειτε", -12, 1, 0),
    Among("ηθειτε", -1, 1, 0),
    Among("η", 0, 1, 0),
    Among("ι", 0, 1, 0),
    Among("ασαι", -1, 1, 0),
    Among("εσαι", -2, 1, 0),
    Among("ιεσαι", -1, 1, 0),
    Among("αται", -4, 1, 0),
    Among("εται", -5, 1, 0),
    Among("ιεται", -1, 1, 0),
    Among("ουνται", -7, 1, 0),
    Among("ιουνται", -1, 1, 0),
    Among("ονται", -9, 1, 0),
    Among("ουμαι", -10, 1, 0),
    Among("αμαι", -11, 1, 0),
    Among("ιεμαι", -12, 1, 0),
    Among("ομαι", -13, 1, 0),
    Among("ει", -14, 1, 0),
    Among("ησει", -1, 1, 0),
    Among("αει", -2, 1, 0),
    Among("ηθει", -3, 1, 0),
    Among("οι", -18, 1, 0),
    Among("ουν", 0, 1, 0),
    Among("ησουν", -1, 1, 0),
    Among("οσουν", -2, 1, 0),
    Among("ιοσουν", -1, 1, 0),
    Among("ηθουν", -4, 1, 0),
    Among("ομουν", -5, 1, 0),
    Among("ιομουν", -1, 1, 0),
    Among("ων", 0, 1, 0),
    Among("ηδων", -1, 1, 0),
    Among("αν", 0, 1, 0),
    Among("ουσαν", -1, 1, 0),
    Among("οντουσαν", -1, 1, 0),
    Among("ιοντουσαν", -1, 1, 0),
    Among("ησαν", -4, 1, 0),
    Among("οσασταν", -5, 1, 0),
    Among("ιοσασταν", -1, 1, 0),
    Among("ομασταν", -7, 1, 0),
    Among("ιομασταν", -1, 1, 0),
    Among("ουνταν", -9, 1, 0),
    Among("ιουνταν", -1, 1, 0),
    Among("ονταν", -11, 1, 0),
    Among("ιονταν", -1, 1, 0),
    Among("οταν", -13, 1, 0),
    Among("ιοταν", -1, 1, 0),
    Among("αγαν", -15, 1, 0),
    Among("ηκαν", -16, 1, 0),
    Among("ηθηκαν", -1, 1, 0),
    Among("ο", 0, 1, 0),
];
static A_65: &[Among] = &[
    Among("εστερ", 0, 1, 0),
    Among("υτερ", 0, 1, 0),
    Among("ωτερ", 0, 1, 0),
    Among("οτερ", 0, 1, 0),
    Among("εστατ", 0, 1, 0),
    Among("υτατ", 0, 1, 0),
    Among("ωτατ", 0, 1, 0),
    Among("οτατ", 0, 1, 0),
];
static G_V: &[u8] = &[81, 65, 16, 1];
static G_V2: &[u8] = &[81, 65, 0, 1];

#[derive(Default)]
struct Local {
    b_test1: bool,
}

fn r_has_min_length(z: &mut Word) -> Stem {
    Ok(z.chars() >= 3)
}

fn r_tolower(z: &mut Word) -> Stem {
    let mut among_var;
    'loop1: loop {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        among_var = z.among_back(A_0);
        z.bra = z.c;
        'lab0: {
            match among_var {
                1 => {
                    z.replace("α")?;
                }
                2 => {
                    z.replace("β")?;
                }
                3 => {
                    z.replace("γ")?;
                }
                4 => {
                    z.replace("δ")?;
                }
                5 => {
                    z.replace("ε")?;
                }
                6 => {
                    z.replace("ζ")?;
                }
                7 => {
                    z.replace("η")?;
                }
                8 => {
                    z.replace("θ")?;
                }
                9 => {
                    z.replace("ι")?;
                }
                10 => {
                    z.replace("κ")?;
                }
                11 => {
                    z.replace("λ")?;
                }
                12 => {
                    z.replace("μ")?;
                }
                13 => {
                    z.replace("ν")?;
                }
                14 => {
                    z.replace("ξ")?;
                }
                15 => {
                    z.replace("ο")?;
                }
                16 => {
                    z.replace("π")?;
                }
                17 => {
                    z.replace("ρ")?;
                }
                18 => {
                    z.replace("σ")?;
                }
                19 => {
                    z.replace("τ")?;
                }
                20 => {
                    z.replace("υ")?;
                }
                21 => {
                    z.replace("φ")?;
                }
                22 => {
                    z.replace("χ")?;
                }
                23 => {
                    z.replace("ψ")?;
                }
                24 => {
                    z.replace("ω")?;
                }
                25 => {
                    let ret = z.skip_back(1);
                    if ret < 0 {
                        break 'lab0;
                    }
                    z.c = ret;
                }
                _ => {}
            }
            continue 'loop1;
        }
        z.c = z.l - v_1;
        break 'loop1;
    }
    Ok(true)
}

fn r_step_1(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    let among_var = z.among_back(A_1);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            z.replace("φα")?;
        }
        2 => {
            z.replace("σκα")?;
        }
        3 => {
            z.replace("ολο")?;
        }
        4 => {
            z.replace("σο")?;
        }
        5 => {
            z.replace("τατο")?;
        }
        6 => {
            z.replace("κρε")?;
        }
        7 => {
            z.replace("περ")?;
        }
        8 => {
            z.replace("τερ")?;
        }
        9 => {
            z.replace("φω")?;
        }
        10 => {
            z.replace("καθεστ")?;
        }
        11 => {
            z.replace("γεγον")?;
        }
        _ => {}
    }
    l.b_test1 = false;
    Ok(true)
}

fn r_step_s1(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.among_back(A_3) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    z.ket = z.c;
    z.bra = z.c;
    let among_var = z.among_back(A_2);
    if among_var == 0 {
        return Ok(false);
    }
    if z.c > z.lb {
        return Ok(false);
    }
    match among_var {
        1 => {
            z.replace("ι")?;
        }
        2 => {
            z.replace("ιζ")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_step_s2(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.among_back(A_5) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    z.ket = z.c;
    z.bra = z.c;
    if z.among_back(A_4) == 0 {
        return Ok(false);
    }
    if z.c > z.lb {
        return Ok(false);
    }
    z.replace("ων")?;
    Ok(true)
}

fn r_step_s3(z: &mut Word, l: &mut Local) -> Stem {
    'once1: {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        'lab0: {
            if !z.ends("ισα") {
                break 'lab0;
            }
            z.bra = z.c;
            if z.c > z.lb {
                break 'lab0;
            }
            z.replace("ισ")?;
            break 'once1;
        }
        z.c = z.l - v_1;
        z.ket = z.c;
    }
    if z.among_back(A_7) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    z.ket = z.c;
    z.bra = z.c;
    let among_var = z.among_back(A_6);
    if among_var == 0 {
        return Ok(false);
    }
    if z.c > z.lb {
        return Ok(false);
    }
    match among_var {
        1 => {
            z.replace("ι")?;
        }
        2 => {
            z.replace("ισ")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_step_s4(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.among_back(A_9) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    z.ket = z.c;
    z.bra = z.c;
    if z.c - 3 <= z.lb
        || z.at(z.c - 1) >> 5 != 5
        || ((-2145255424 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
    {
        return Ok(false);
    }
    if z.among_back(A_8) == 0 {
        return Ok(false);
    }
    if z.c > z.lb {
        return Ok(false);
    }
    z.replace("ι")?;
    Ok(true)
}

fn r_step_s5(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.among_back(A_11) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    z.ket = z.c;
    z.bra = z.c;
    let among_var = z.among_back(A_10);
    if among_var == 0 {
        return Ok(false);
    }
    if z.c > z.lb {
        return Ok(false);
    }
    match among_var {
        1 => {
            z.replace("ι")?;
        }
        2 => {
            z.replace("ιστ")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_step_s6(z: &mut Word, l: &mut Local) -> Stem {
    let mut among_var;
    z.ket = z.c;
    if z.among_back(A_14) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    'once1: {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        z.bra = z.c;
        'lab0: {
            if z.c - 3 <= z.lb || z.at(z.c - 1) != 181 {
                break 'lab0;
            }
            among_var = z.among_back(A_12);
            if among_var == 0 {
                break 'lab0;
            }
            if z.c > z.lb {
                break 'lab0;
            }
            match among_var {
                1 => {
                    z.replace("ισμ")?;
                }
                2 => {
                    z.replace("ι")?;
                }
                _ => {}
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        z.ket = z.c;
        if z.c - 9 <= z.lb || (z.at(z.c - 1) != 186 && z.at(z.c - 1) != 189) {
            return Ok(false);
        }
        among_var = z.among_back(A_13);
        if among_var == 0 {
            return Ok(false);
        }
        z.bra = z.c;
        match among_var {
            1 => {
                z.replace("αγνωστ")?;
            }
            2 => {
                z.replace("ατομ")?;
            }
            3 => {
                z.replace("γνωστ")?;
            }
            4 => {
                z.replace("εθν")?;
            }
            5 => {
                z.replace("εκλεκτ")?;
            }
            6 => {
                z.replace("σκεπτ")?;
            }
            7 => {
                z.replace("τοπ")?;
            }
            8 => {
                z.replace("αλεξανδρ")?;
            }
            9 => {
                z.replace("βυζαντ")?;
            }
            10 => {
                z.replace("θεατρ")?;
            }
            _ => {}
        }
    }
    Ok(true)
}

fn r_step_s7(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 9 <= z.lb || (z.at(z.c - 1) != 177 && z.at(z.c - 1) != 185) {
        return Ok(false);
    }
    if z.among_back(A_16) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    z.ket = z.c;
    z.bra = z.c;
    if z.c - 1 <= z.lb || (z.at(z.c - 1) != 131 && z.at(z.c - 1) != 135) {
        return Ok(false);
    }
    if z.among_back(A_15) == 0 {
        return Ok(false);
    }
    if z.c > z.lb {
        return Ok(false);
    }
    z.replace("αρακ")?;
    Ok(true)
}

fn r_step_s8(z: &mut Word, l: &mut Local) -> Stem {
    let among_var;
    z.ket = z.c;
    if z.among_back(A_18) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    'once1: {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        z.bra = z.c;
        among_var = z.among_back(A_17);
        'lab0: {
            if among_var == 0 {
                break 'lab0;
            }
            if z.c > z.lb {
                break 'lab0;
            }
            match among_var {
                1 => {
                    z.replace("ακ")?;
                }
                2 => {
                    z.replace("ιτσ")?;
                }
                _ => {}
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        z.ket = z.c;
        z.bra = z.c;
        if !z.ends("κορ") {
            return Ok(false);
        }
        z.replace("ιτσ")?;
    }
    Ok(true)
}

fn r_step_s9(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 7 <= z.lb
        || z.at(z.c - 1) >> 5 != 5
        || ((-1610481664 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
    {
        return Ok(false);
    }
    if z.among_back(A_21) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    'once1: {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        z.bra = z.c;
        'lab0: {
            if z.among_back(A_19) == 0 {
                break 'lab0;
            }
            if z.c > z.lb {
                break 'lab0;
            }
            z.replace("ιδ")?;
            break 'once1;
        }
        z.c = z.l - v_1;
        z.ket = z.c;
        z.bra = z.c;
        if z.c - 1 <= z.lb || (z.at(z.c - 1) != 181 && z.at(z.c - 1) != 189) {
            return Ok(false);
        }
        if z.among_back(A_20) == 0 {
            return Ok(false);
        }
        z.replace("ιδ")?;
    }
    Ok(true)
}

fn r_step_s10(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.among_back(A_23) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    z.ket = z.c;
    z.bra = z.c;
    if z.among_back(A_22) == 0 {
        return Ok(false);
    }
    if z.c > z.lb {
        return Ok(false);
    }
    z.replace("ισκ")?;
    Ok(true)
}

fn r_step_2a(z: &mut Word) -> Stem {
    z.ket = z.c;
    if z.c - 7 <= z.lb || (z.at(z.c - 1) != 131 && z.at(z.c - 1) != 189) {
        return Ok(false);
    }
    if z.among_back(A_24) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    {
        let v_1 = z.l - z.c;
        'lab0: {
            if z.among_back(A_25) == 0 {
                break 'lab0;
            }
            return Ok(false);
        }
        z.c = z.l - v_1;
    }
    {
        let saved_c = z.c;
        z.insert(z.c, z.c, "αδ")?;
        z.c = saved_c;
    }
    Ok(true)
}

fn r_step_2b(z: &mut Word) -> Stem {
    z.ket = z.c;
    if z.c - 7 <= z.lb || (z.at(z.c - 1) != 131 && z.at(z.c - 1) != 189) {
        return Ok(false);
    }
    if z.among_back(A_26) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    z.ket = z.c;
    z.bra = z.c;
    if z.c - 3 <= z.lb || (z.at(z.c - 1) != 128 && z.at(z.c - 1) != 187) {
        return Ok(false);
    }
    if z.among_back(A_27) == 0 {
        return Ok(false);
    }
    z.replace("εδ")?;
    Ok(true)
}

fn r_step_2c(z: &mut Word) -> Stem {
    z.ket = z.c;
    if z.c - 9 <= z.lb || (z.at(z.c - 1) != 131 && z.at(z.c - 1) != 189) {
        return Ok(false);
    }
    if z.among_back(A_28) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    z.ket = z.c;
    z.bra = z.c;
    if z.among_back(A_29) == 0 {
        return Ok(false);
    }
    z.replace("ουδ")?;
    Ok(true)
}

fn r_step_2d(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 5 <= z.lb || (z.at(z.c - 1) != 131 && z.at(z.c - 1) != 189) {
        return Ok(false);
    }
    if z.among_back(A_30) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    z.ket = z.c;
    z.bra = z.c;
    if z.among_back(A_31) == 0 {
        return Ok(false);
    }
    if z.c > z.lb {
        return Ok(false);
    }
    z.replace("ε")?;
    Ok(true)
}

fn r_step_3(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.among_back(A_32) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    z.ket = z.c;
    z.bra = z.c;
    if z.inside_back(G_V, 945, 969, false) != 0 {
        return Ok(false);
    }
    z.replace("ι")?;
    Ok(true)
}

fn r_step_4(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.among_back(A_33) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    'once1: {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        z.bra = z.c;
        'lab0: {
            if z.inside_back(G_V, 945, 969, false) != 0 {
                break 'lab0;
            }
            z.replace("ικ")?;
            break 'once1;
        }
        z.c = z.l - v_1;
        z.ket = z.c;
    }
    z.bra = z.c;
    if z.among_back(A_34) == 0 {
        return Ok(false);
    }
    if z.c > z.lb {
        return Ok(false);
    }
    z.replace("ικ")?;
    Ok(true)
}

fn r_step_5a(z: &mut Word, l: &mut Local) -> Stem {
    {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        'lab0: {
            if !z.ends("αγαμε") {
                break 'lab0;
            }
            z.bra = z.c;
            if z.c > z.lb {
                break 'lab0;
            }
            z.replace("αγαμ")?;
        }
        z.c = z.l - v_1;
    }
    {
        let v_2 = z.l - z.c;
        z.ket = z.c;
        'lab1: {
            if z.c - 9 <= z.lb || z.at(z.c - 1) != 181 {
                break 'lab1;
            }
            if z.among_back(A_35) == 0 {
                break 'lab1;
            }
            z.bra = z.c;
            z.delete()?;
            l.b_test1 = false;
        }
        z.c = z.l - v_2;
    }
    z.ket = z.c;
    if !z.ends("αμε") {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    z.ket = z.c;
    z.bra = z.c;
    if z.among_back(A_36) == 0 {
        return Ok(false);
    }
    if z.c > z.lb {
        return Ok(false);
    }
    z.replace("αμ")?;
    Ok(true)
}

fn r_step_5b(z: &mut Word, l: &mut Local) -> Stem {
    {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        'lab0: {
            if z.c - 9 <= z.lb || z.at(z.c - 1) != 181 {
                break 'lab0;
            }
            if z.among_back(A_38) == 0 {
                break 'lab0;
            }
            z.bra = z.c;
            z.delete()?;
            l.b_test1 = false;
            z.ket = z.c;
            z.bra = z.c;
            if z.c - 3 <= z.lb || (z.at(z.c - 1) != 129 && z.at(z.c - 1) != 131) {
                break 'lab0;
            }
            if z.among_back(A_37) == 0 {
                break 'lab0;
            }
            if z.c > z.lb {
                break 'lab0;
            }
            z.replace("αγαν")?;
        }
        z.c = z.l - v_1;
    }
    z.ket = z.c;
    if !z.ends("ανε") {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    'once1: {
        let v_2 = z.l - z.c;
        z.ket = z.c;
        z.bra = z.c;
        'lab1: {
            if z.inside_back(G_V2, 945, 969, false) != 0 {
                break 'lab1;
            }
            z.replace("αν")?;
            break 'once1;
        }
        z.c = z.l - v_2;
        z.ket = z.c;
    }
    z.bra = z.c;
    if z.among_back(A_39) == 0 {
        return Ok(false);
    }
    if z.c > z.lb {
        return Ok(false);
    }
    z.replace("αν")?;
    Ok(true)
}

fn r_step_5c(z: &mut Word, l: &mut Local) -> Stem {
    {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        'lab0: {
            if !z.ends("ησετε") {
                break 'lab0;
            }
            z.bra = z.c;
            z.delete()?;
            l.b_test1 = false;
        }
        z.c = z.l - v_1;
    }
    z.ket = z.c;
    if !z.ends("ετε") {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    'once1: {
        let v_2 = z.l - z.c;
        z.ket = z.c;
        z.bra = z.c;
        'lab1: {
            if z.inside_back(G_V2, 945, 969, false) != 0 {
                break 'lab1;
            }
            z.replace("ετ")?;
            break 'once1;
        }
        z.c = z.l - v_2;
        z.ket = z.c;
        z.bra = z.c;
        'lab2: {
            if z.among_back(A_40) == 0 {
                break 'lab2;
            }
            z.replace("ετ")?;
            break 'once1;
        }
        z.c = z.l - v_2;
        z.ket = z.c;
    }
    z.bra = z.c;
    if z.among_back(A_41) == 0 {
        return Ok(false);
    }
    if z.c > z.lb {
        return Ok(false);
    }
    z.replace("ετ")?;
    Ok(true)
}

fn r_step_5d(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 9 <= z.lb || z.at(z.c - 1) != 131 {
        return Ok(false);
    }
    if z.among_back(A_42) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    'once1: {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        z.bra = z.c;
        'lab0: {
            if !z.ends("αρχ") {
                break 'lab0;
            }
            if z.c > z.lb {
                break 'lab0;
            }
            z.replace("οντ")?;
            break 'once1;
        }
        z.c = z.l - v_1;
        z.ket = z.c;
        z.bra = z.c;
        if !z.ends("κρε") {
            return Ok(false);
        }
        z.replace("ωντ")?;
    }
    Ok(true)
}

fn r_step_5e(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 11 <= z.lb || z.at(z.c - 1) != 181 {
        return Ok(false);
    }
    if z.among_back(A_43) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    z.ket = z.c;
    z.bra = z.c;
    if !z.ends("ον") {
        return Ok(false);
    }
    if z.c > z.lb {
        return Ok(false);
    }
    z.replace("ομαστ")?;
    Ok(true)
}

fn r_step_5f(z: &mut Word, l: &mut Local) -> Stem {
    {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        'lab0: {
            if !z.ends("ιεστε") {
                break 'lab0;
            }
            z.bra = z.c;
            z.delete()?;
            l.b_test1 = false;
            z.ket = z.c;
            z.bra = z.c;
            if z.c - 1 <= z.lb || (z.at(z.c - 1) != 128 && z.at(z.c - 1) != 134) {
                break 'lab0;
            }
            if z.among_back(A_44) == 0 {
                break 'lab0;
            }
            if z.c > z.lb {
                break 'lab0;
            }
            z.replace("ιεστ")?;
        }
        z.c = z.l - v_1;
    }
    z.ket = z.c;
    if !z.ends("εστε") {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    z.ket = z.c;
    z.bra = z.c;
    if z.among_back(A_45) == 0 {
        return Ok(false);
    }
    if z.c > z.lb {
        return Ok(false);
    }
    z.replace("ιεστ")?;
    Ok(true)
}

fn r_step_5g(z: &mut Word, l: &mut Local) -> Stem {
    {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        'lab0: {
            if z.among_back(A_46) == 0 {
                break 'lab0;
            }
            z.bra = z.c;
            z.delete()?;
            l.b_test1 = false;
        }
        z.c = z.l - v_1;
    }
    z.ket = z.c;
    if z.among_back(A_49) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    'once1: {
        let v_2 = z.l - z.c;
        z.ket = z.c;
        z.bra = z.c;
        'lab1: {
            if z.among_back(A_47) == 0 {
                break 'lab1;
            }
            z.replace("ηκ")?;
            break 'once1;
        }
        z.c = z.l - v_2;
        z.ket = z.c;
        z.bra = z.c;
        if z.c - 1 <= z.lb || z.at(z.c - 1) != 184 {
            return Ok(false);
        }
        if z.among_back(A_48) == 0 {
            return Ok(false);
        }
        if z.c > z.lb {
            return Ok(false);
        }
        z.replace("ηκ")?;
    }
    Ok(true)
}

fn r_step_5h(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.among_back(A_52) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    'once1: {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        z.bra = z.c;
        'lab0: {
            if z.among_back(A_50) == 0 {
                break 'lab0;
            }
            z.replace("ουσ")?;
            break 'once1;
        }
        z.c = z.l - v_1;
        z.ket = z.c;
        z.bra = z.c;
        if z.among_back(A_51) == 0 {
            return Ok(false);
        }
        if z.c > z.lb {
            return Ok(false);
        }
        z.replace("ουσ")?;
    }
    Ok(true)
}

fn r_step_5i(z: &mut Word, l: &mut Local) -> Stem {
    let among_var;
    z.ket = z.c;
    if z.among_back(A_55) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    'once1: {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        z.bra = z.c;
        'lab0: {
            if !z.ends("κολλ") {
                break 'lab0;
            }
            z.replace("αγ")?;
            break 'once1;
        }
        z.c = z.l - v_1;
        'once2: {
            let v_2 = z.l - z.c;
            z.ket = z.c;
            z.bra = z.c;
            among_var = z.among_back(A_53);
            'lab1: {
                if among_var == 0 {
                    break 'lab1;
                }
                if among_var == 1 {
                    z.replace("αγ")?;
                }
                break 'once2;
            }
            z.c = z.l - v_2;
            z.ket = z.c;
            z.bra = z.c;
            if z.among_back(A_54) == 0 {
                return Ok(false);
            }
            if z.c > z.lb {
                return Ok(false);
            }
            z.replace("αγ")?;
        }
    }
    Ok(true)
}

fn r_step_5j(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.among_back(A_56) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    z.ket = z.c;
    z.bra = z.c;
    if z.c - 1 <= z.lb || z.at(z.c - 1) != 189 {
        return Ok(false);
    }
    if z.among_back(A_57) == 0 {
        return Ok(false);
    }
    if z.c > z.lb {
        return Ok(false);
    }
    z.replace("ησ")?;
    Ok(true)
}

fn r_step_5k(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if !z.ends("ηστε") {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    z.ket = z.c;
    z.bra = z.c;
    if z.among_back(A_58) == 0 {
        return Ok(false);
    }
    if z.c > z.lb {
        return Ok(false);
    }
    z.replace("ηστ")?;
    Ok(true)
}

fn r_step_5l(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 7 <= z.lb || z.at(z.c - 1) != 181 {
        return Ok(false);
    }
    if z.among_back(A_59) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    z.ket = z.c;
    z.bra = z.c;
    if z.among_back(A_60) == 0 {
        return Ok(false);
    }
    if z.c > z.lb {
        return Ok(false);
    }
    z.replace("ουν")?;
    Ok(true)
}

fn r_step_5m(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 7 <= z.lb || z.at(z.c - 1) != 181 {
        return Ok(false);
    }
    if z.among_back(A_61) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.b_test1 = false;
    z.ket = z.c;
    z.bra = z.c;
    if z.among_back(A_62) == 0 {
        return Ok(false);
    }
    if z.c > z.lb {
        return Ok(false);
    }
    z.replace("ουμ")?;
    Ok(true)
}

fn r_step_6(z: &mut Word, l: &mut Local) -> Stem {
    {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        'lab0: {
            if z.among_back(A_63) == 0 {
                break 'lab0;
            }
            z.bra = z.c;
            z.replace("μα")?;
        }
        z.c = z.l - v_1;
    }
    if !l.b_test1 {
        return Ok(false);
    }
    z.ket = z.c;
    if z.among_back(A_64) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    Ok(true)
}

fn r_step_7(z: &mut Word) -> Stem {
    z.ket = z.c;
    if z.c - 7 <= z.lb || (z.at(z.c - 1) != 129 && z.at(z.c - 1) != 132) {
        return Ok(false);
    }
    if z.among_back(A_65) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    Ok(true)
}

/// Leaves the stem in the word.
pub fn stem(z: &mut Word) -> Stem {
    let l = &mut Local::default();
    z.lb = z.c;
    z.c = z.l;
    {
        let v_1 = z.l - z.c;
        r_tolower(z)?;
        z.c = z.l - v_1;
    }
    if !r_has_min_length(z)? {
        return Ok(false);
    }
    l.b_test1 = true;
    {
        let v_2 = z.l - z.c;
        r_step_1(z, l)?;
        z.c = z.l - v_2;
    }
    {
        let v_3 = z.l - z.c;
        r_step_s1(z, l)?;
        z.c = z.l - v_3;
    }
    {
        let v_4 = z.l - z.c;
        r_step_s2(z, l)?;
        z.c = z.l - v_4;
    }
    {
        let v_5 = z.l - z.c;
        r_step_s3(z, l)?;
        z.c = z.l - v_5;
    }
    {
        let v_6 = z.l - z.c;
        r_step_s4(z, l)?;
        z.c = z.l - v_6;
    }
    {
        let v_7 = z.l - z.c;
        r_step_s5(z, l)?;
        z.c = z.l - v_7;
    }
    {
        let v_8 = z.l - z.c;
        r_step_s6(z, l)?;
        z.c = z.l - v_8;
    }
    {
        let v_9 = z.l - z.c;
        r_step_s7(z, l)?;
        z.c = z.l - v_9;
    }
    {
        let v_10 = z.l - z.c;
        r_step_s8(z, l)?;
        z.c = z.l - v_10;
    }
    {
        let v_11 = z.l - z.c;
        r_step_s9(z, l)?;
        z.c = z.l - v_11;
    }
    {
        let v_12 = z.l - z.c;
        r_step_s10(z, l)?;
        z.c = z.l - v_12;
    }
    {
        let v_13 = z.l - z.c;
        r_step_2a(z)?;
        z.c = z.l - v_13;
    }
    {
        let v_14 = z.l - z.c;
        r_step_2b(z)?;
        z.c = z.l - v_14;
    }
    {
        let v_15 = z.l - z.c;
        r_step_2c(z)?;
        z.c = z.l - v_15;
    }
    {
        let v_16 = z.l - z.c;
        r_step_2d(z, l)?;
        z.c = z.l - v_16;
    }
    {
        let v_17 = z.l - z.c;
        r_step_3(z, l)?;
        z.c = z.l - v_17;
    }
    {
        let v_18 = z.l - z.c;
        r_step_4(z, l)?;
        z.c = z.l - v_18;
    }
    {
        let v_19 = z.l - z.c;
        r_step_5a(z, l)?;
        z.c = z.l - v_19;
    }
    {
        let v_20 = z.l - z.c;
        r_step_5b(z, l)?;
        z.c = z.l - v_20;
    }
    {
        let v_21 = z.l - z.c;
        r_step_5c(z, l)?;
        z.c = z.l - v_21;
    }
    {
        let v_22 = z.l - z.c;
        r_step_5d(z, l)?;
        z.c = z.l - v_22;
    }
    {
        let v_23 = z.l - z.c;
        r_step_5e(z, l)?;
        z.c = z.l - v_23;
    }
    {
        let v_24 = z.l - z.c;
        r_step_5f(z, l)?;
        z.c = z.l - v_24;
    }
    {
        let v_25 = z.l - z.c;
        r_step_5g(z, l)?;
        z.c = z.l - v_25;
    }
    {
        let v_26 = z.l - z.c;
        r_step_5h(z, l)?;
        z.c = z.l - v_26;
    }
    {
        let v_27 = z.l - z.c;
        r_step_5j(z, l)?;
        z.c = z.l - v_27;
    }
    {
        let v_28 = z.l - z.c;
        r_step_5i(z, l)?;
        z.c = z.l - v_28;
    }
    {
        let v_29 = z.l - z.c;
        r_step_5k(z, l)?;
        z.c = z.l - v_29;
    }
    {
        let v_30 = z.l - z.c;
        r_step_5l(z, l)?;
        z.c = z.l - v_30;
    }
    {
        let v_31 = z.l - z.c;
        r_step_5m(z, l)?;
        z.c = z.l - v_31;
    }
    {
        let v_32 = z.l - z.c;
        r_step_6(z, l)?;
        z.c = z.l - v_32;
    }
    {
        let v_33 = z.l - z.c;
        r_step_7(z)?;
        z.c = z.l - v_33;
    }
    z.c = z.lb;
    Ok(true)
}
