//! Evaluation arms shared by the development replays and semantic gate.

use rb_engine::{GraphTrial, Qualification};
use rb_search::FusionMode;
use serde::Serialize;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Strategy {
    Linear,
    InstrumentedLinear,
    Qualification,
    Graph,
    Combined,
}

/// A public strategy label alone cannot identify which qualification rule ran.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TrialStrategy {
    Qualification(Qualification),
    Graph(GraphTrial),
    Combined,
    #[serde(untagged)]
    Base(Strategy),
}

/// Independent axes first, then the frozen joint rule and its uncertainty counterfactual.
pub(crate) const QUALIFICATION_ARMS: [Qualification; 5] = [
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

    /// Unimplemented arms cannot be certified, even by a matching label.
    pub fn verify(self, executed: Option<Self>) -> anyhow::Result<()> {
        anyhow::ensure!(
            matches!(self, Self::Linear | Self::InstrumentedLinear),
            "unavailable evaluation strategy: {self:?}"
        );
        anyhow::ensure!(
            executed == Some(self),
            "requested {self:?}, execution evidence: {executed:?}"
        );
        Ok(())
    }
}

impl TrialStrategy {
    pub(crate) fn configure<B: rb_engine::MemoryBackend, P: rb_embed::EmbeddingProvider>(
        self,
        engine: rb_engine::MemoryEngine<B, P>,
    ) -> rb_engine::MemoryEngine<B, P> {
        match self {
            Self::Base(_) => engine,
            Self::Qualification(arm) => engine.with_qualification(arm),
            Self::Graph(mode) => engine.with_graph_trial(mode),
            Self::Combined => engine
                .with_qualification(Qualification::Joint)
                .with_graph_trial(GraphTrial::Admit),
        }
    }

    /// Reject unsupported combinations rather than silently certifying a
    /// different strategy (including plain Linear) under the requested name.
    pub(crate) fn from_graph_dispatch(
        fusion: FusionMode,
        qualification: Option<Qualification>,
        graph: Option<GraphTrial>,
        instrumented: bool,
    ) -> Option<Self> {
        match (fusion, qualification, graph) {
            (_, None, None) => Strategy::from_execution(fusion, instrumented).map(Self::Base),
            (FusionMode::Linear, Some(arm), None) => Some(Self::Qualification(arm)),
            (FusionMode::Linear, None, Some(mode)) => Some(Self::Graph(mode)),
            (FusionMode::Linear, Some(Qualification::Joint), Some(GraphTrial::Admit)) => {
                Some(Self::Combined)
            }
            _ => None,
        }
    }

    pub(crate) fn verify(self, executed: Option<Self>) -> anyhow::Result<()> {
        if let Self::Base(requested) = self {
            return requested.verify(match executed {
                Some(Self::Base(actual)) => Some(actual),
                _ => None,
            });
        }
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
    use super::TrialStrategy;
    use rb_search::FusionMode;

    #[test]
    fn rejects_missing_substituted_and_unavailable_execution() {
        for arm in [Linear, InstrumentedLinear] {
            assert!(arm.verify(None).is_err());
            assert!(arm.verify(Some(arm)).is_ok());
        }
        assert!(InstrumentedLinear.verify(Some(Linear)).is_err());
        assert!(Linear.verify(Some(InstrumentedLinear)).is_err());
        let joint = TrialStrategy::Qualification(rb_engine::Qualification::Joint);
        assert!(joint.verify(None).is_err());
        assert!(joint.verify(Some(joint)).is_ok());
        assert!(joint.verify(Some(TrialStrategy::Base(Linear))).is_err());
        assert!(joint
            .verify(Some(TrialStrategy::Qualification(
                rb_engine::Qualification::Property
            )))
            .is_err());
        assert!(joint
            .verify(TrialStrategy::from_graph_dispatch(
                FusionMode::Rrf,
                Some(rb_engine::Qualification::Joint),
                None,
                false,
            ))
            .is_err());
        for arm in [Qualification, Graph, Combined] {
            assert!(arm.verify(Some(Linear)).is_err());
            assert!(arm.verify(Some(arm)).is_err());
        }
    }

    #[test]
    fn graph_receipts_do_not_certify_discovery_or_fallback_as_admission() {
        use rb_engine::{
            GraphTrial::{Admit, Discover},
            Qualification::Joint,
        };
        let actual = |q, g| TrialStrategy::from_graph_dispatch(FusionMode::Linear, q, g, true);
        let graph = TrialStrategy::Graph(Admit);
        assert!(graph.verify(actual(None, Some(Admit))).is_ok());
        assert!(graph.verify(actual(None, Some(Discover))).is_err());
        assert!(graph.verify(actual(None, None)).is_err());
        assert!(graph.verify(actual(Some(Joint), Some(Admit))).is_err());
        assert!(TrialStrategy::Combined
            .verify(actual(Some(Joint), Some(Admit)))
            .is_ok());
        assert!(TrialStrategy::Combined
            .verify(actual(Some(Joint), None))
            .is_err());
        assert!(TrialStrategy::Combined
            .verify(actual(Some(Joint), Some(Discover)))
            .is_err());
        assert!(
            TrialStrategy::from_graph_dispatch(FusionMode::Rrf, None, Some(Admit), true).is_none()
        );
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
