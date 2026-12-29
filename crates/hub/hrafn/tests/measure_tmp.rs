//! TEMPORARY, removed after the red run: at which depth each walk fails on a 2 MiB thread. One test per walk and depth.

use crate::deep::*;

macro_rules! at {
    ($($name:ident: $n:literal),*) => {
        $(mod $name {
            use super::*;
            #[test]
            fn chunk() { chunk_rust($n); }
            #[test]
            fn use_add() { add_to_use($n); }
            #[test]
            fn use_remove() { remove_from_use($n); }
            #[test]
            fn cfg_move() { move_before_deep_cfg($n); }
            #[test]
            fn pattern() { pattern_of($n); }
            #[test]
            fn compare() { same_twice($n); }
            #[test]
            fn inline() { inline_names($n); }
        })*
    };
}

at!(n100: 100, n300: 300, n1000: 1000, n3000: 3000, n10000: 10000, n30000: 30000);
