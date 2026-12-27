//! Evaluation arms shared by the development replays and semantic gate.

use rb_engine::Qualification;
use rb_search::FusionMode;
use serde::Serialize;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Strategy {
    Linear,
    InstrumentedLinear,
    Qualification(Qualification),
    Graph,
    Combined,
}

/// Independent axes first, then the frozen joint rule and its uncertainty counterfactual.
pub const QUALIFICATION_ARMS: [Qualification; 5] = [
    Qualification::Qualifier,
    Qualification::Property,
    Qualification::Vector,
    Qualification::Joint,
    Qualification::RejectUncertain,
];

impl Strategy {
    /// Use the actual rank dispatch and completed observation, not the requested arm.
    pub fn from_execution(fusion: FusionMode, instrumented: bool) -> Option<Self> {
        match fusion {
            FusionMode::Linear if instrumented => Some(Self::InstrumentedLinear),
            FusionMode::Linear => Some(Self::Linear),
            FusionMode::Rrf => None,
        }
    }

    pub(crate) fn from_dispatch(
        fusion: FusionMode,
        executed: Option<Qualification>,
        instrumented: bool,
    ) -> Option<Self> {
        match (fusion, executed) {
            (FusionMode::Linear, Some(arm)) => Some(Self::Qualification(arm)),
            (_, None) => Self::from_execution(fusion, instrumented),
            (FusionMode::Rrf, Some(_)) => None,
        }
    }

    /// Unimplemented arms cannot be certified, even by a matching label.
    pub fn verify(self, executed: Option<Self>) -> anyhow::Result<()> {
        anyhow::ensure!(
            matches!(
                self,
                Self::Linear | Self::InstrumentedLinear | Self::Qualification(_)
            ),
            "unavailable evaluation strategy: {self:?}"
        );
        anyhow::ensure!(
            executed == Some(self),
            "requested {self:?}, execution evidence: {executed:?}"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Strategy::{self, Combined, Graph, InstrumentedLinear, Linear, Qualification};
    use rb_search::FusionMode;

    #[test]
    fn rejects_missing_substituted_and_unavailable_execution() {
        for arm in [
            Linear,
            InstrumentedLinear,
            Qualification(rb_engine::Qualification::Joint),
        ] {
            assert!(arm.verify(None).is_err());
            assert!(arm.verify(Some(arm)).is_ok());
        }
        assert!(InstrumentedLinear.verify(Some(Linear)).is_err());
        assert!(Linear.verify(Some(InstrumentedLinear)).is_err());
        let joint = Qualification(rb_engine::Qualification::Joint);
        assert!(joint.verify(Some(Linear)).is_err());
        assert!(joint
            .verify(Some(Qualification(rb_engine::Qualification::Property)))
            .is_err());
        assert!(joint
            .verify(Strategy::from_dispatch(
                FusionMode::Rrf,
                Some(rb_engine::Qualification::Joint),
                false,
            ))
            .is_err());
        for arm in [Graph, Combined] {
            assert!(arm.verify(Some(Linear)).is_err());
            assert!(arm.verify(Some(arm)).is_err());
        }
    }

    #[test]
    fn rrf_diagnostics_cannot_supply_linear_evidence() {
        for observed in [false, true] {
            assert_eq!(Strategy::from_execution(FusionMode::Rrf, observed), None);
        }
        assert_eq!(
            Strategy::from_execution(FusionMode::Linear, false),
            Some(Linear)
        );
        assert_eq!(
            Strategy::from_execution(FusionMode::Linear, true),
            Some(InstrumentedLinear)
        );
    }
}
