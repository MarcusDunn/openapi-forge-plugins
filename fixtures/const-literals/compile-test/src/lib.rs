//! Boolean and number `const` schemas (forge-ir 1.x `EnumBool` /
//! `EnumNumber`) lower to fieldless enums that only accept their value.

#[path = "../../out/mod.rs"]
pub mod gen;

#[cfg(test)]
mod tests {
    use super::gen::models::*;
    use serde_json::json;

    #[test]
    fn listed_values_round_trip() {
        let x: X =
            serde_json::from_value(json!({"flag": true, "ratio": 1.5, "neg": -0.25})).unwrap();
        assert_eq!(x.flag, Flag::True);
        assert_eq!(x.ratio, Ratio::V1_5);
        assert_eq!(
            serde_json::to_value(&x).unwrap(),
            json!({"flag": true, "ratio": 1.5, "neg": -0.25})
        );
    }

    #[test]
    fn other_values_are_rejected() {
        assert!(serde_json::from_value::<X>(json!({"flag": false, "ratio": 1.5})).is_err());
        assert!(serde_json::from_value::<X>(json!({"flag": true, "ratio": 2.0})).is_err());
    }

    #[test]
    fn display_matches_the_wire() {
        assert_eq!(Flag::True.to_string(), "true");
        assert_eq!(Ratio::V1_5.to_string(), "1.5");
        assert_eq!(Neg::VNeg0_25.to_string(), "-0.25");
    }
}
