//! Monotone Beta probability calibration (Kull et al., AISTATS 2017) for decision-model
//! relevance probabilities.
//!
//! Calibration parameters are scoped strictly to `(protocol, model, domain)` (or explicit profile
//! configuration) and default to the identity mapping (`p -> p`) for any uncalibrated provider,
//! model, or domain. Never apply code calibration to documents, or one model's calibration to
//! another model.

use crate::config::{ProfileCalibration, ProtocolKind};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CalibrationDomain {
    Code,
    Docs,
    SiteJudge,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BetaCalibrator {
    pub a: f64,
    pub b: f64,
    pub c: f64,
}

impl BetaCalibrator {
    /// Named calibration parameters for the System One `12b` model on code retrieval (`Code` domain).
    pub const fn systemone_12b_code() -> Self {
        Self {
            a: 0.7295,
            b: 1.4501,
            c: -3.7619,
        }
    }

    /// Named calibration parameters for the System One `12b` model on document retrieval/reranking
    /// (`Docs` domain), fitted strictly on Dev splits via 5-fold query-grouped CV (`l2 = 0.05`).
    pub const fn systemone_12b_docs() -> Self {
        Self {
            a: 1.0604,
            b: 0.7571,
            c: -1.5760,
        }
    }

    /// Identity mapping (`p -> p`) used for all uncalibrated providers, models, and domains.
    pub const fn identity() -> Self {
        Self {
            a: 1.0,
            b: 1.0,
            c: 0.0,
        }
    }

    /// Resolve calibration strictly by `(protocol, model, domain)` with optional profile override.
    /// Unknown models/providers/domains always fall back to `identity()`.
    pub fn for_model(
        protocol: ProtocolKind,
        model: &str,
        domain: CalibrationDomain,
        profile_override: Option<&ProfileCalibration>,
    ) -> Self {
        if let Some(ov) = profile_override {
            let explicit = match domain {
                CalibrationDomain::Code => ov.code,
                CalibrationDomain::Docs => ov.docs,
                CalibrationDomain::SiteJudge => ov.site_judge,
            };
            if let Some(cal) = explicit {
                return cal;
            }
        }
        let norm_model = model.trim().to_ascii_lowercase();
        match (protocol, norm_model.as_str(), domain) {
            (ProtocolKind::SystemOne, "12b" | "erica-12b", CalibrationDomain::Code) => {
                Self::systemone_12b_code()
            }
            (ProtocolKind::SystemOne, "12b" | "erica-12b", CalibrationDomain::Docs) => {
                Self::systemone_12b_docs()
            }
            _ => Self::identity(),
        }
    }

    /// Map a raw model probability `p in [0, 1]` to a calibrated posterior probability `in (0, 1)`.
    pub fn calibrate(&self, raw: f64) -> f64 {
        let p = raw.clamp(1e-4, 1.0 - 1e-4);
        let z = self.a * p.ln() - self.b * (1.0 - p).ln() + self.c;
        1.0 / (1.0 + (-z.clamp(-30.0, 30.0)).exp())
    }
}

impl Default for BetaCalibrator {
    fn default() -> Self {
        Self::identity()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beta_calibrator_is_strictly_monotonic_and_debiases_overconfidence() {
        let cal = BetaCalibrator::systemone_12b_code();
        let grid = [0.05, 0.25, 0.50, 0.70, 0.85, 0.92, 0.96, 0.99];
        let mut prev = -1.0;
        for &p in &grid {
            let c = cal.calibrate(p);
            assert!(c > prev, "calibration must be strictly increasing at {p}");
            assert!((0.0..=1.0).contains(&c));
            prev = c;
        }
        assert!(cal.calibrate(0.70) < 0.20);
        assert!(cal.calibrate(0.96) > 0.55);
        assert!((BetaCalibrator::identity().calibrate(0.73) - 0.73).abs() < 1e-6);
    }

    #[test]
    fn calibration_is_strictly_scoped_to_protocol_model_and_domain() {
        // Known (SystemOne, 12b, Code) gets its fitted parameters.
        assert_eq!(
            BetaCalibrator::for_model(ProtocolKind::SystemOne, "12b", CalibrationDomain::Code, None),
            BetaCalibrator::systemone_12b_code()
        );
        // Known (SystemOne, 12b, Docs) gets its own separate Dev-fitted Docs parameters (NEVER Code!).
        assert_eq!(
            BetaCalibrator::for_model(ProtocolKind::SystemOne, "12b", CalibrationDomain::Docs, None),
            BetaCalibrator::systemone_12b_docs()
        );
        assert_ne!(
            BetaCalibrator::systemone_12b_docs(),
            BetaCalibrator::systemone_12b_code()
        );
        // Uncalibrated domains and other models always default to identity!
        assert_eq!(
            BetaCalibrator::for_model(
                ProtocolKind::SystemOne,
                "12b",
                CalibrationDomain::SiteJudge,
                None
            ),
            BetaCalibrator::identity()
        );
        // Never apply 12b calibration to another System One model (e.g. jev-latest) or OpenAI-chat!
        assert_eq!(
            BetaCalibrator::for_model(
                ProtocolKind::SystemOne,
                "jev-latest",
                CalibrationDomain::Code,
                None
            ),
            BetaCalibrator::identity()
        );
        assert_eq!(
            BetaCalibrator::for_model(
                ProtocolKind::OpenAiChat,
                "12b",
                CalibrationDomain::Code,
                None
            ),
            BetaCalibrator::identity()
        );
        // Profile override wins when explicitly supplied for that domain.
        let custom = BetaCalibrator {
            a: 0.9,
            b: 1.1,
            c: -1.5,
        };
        let ov = ProfileCalibration {
            code: None,
            docs: Some(custom),
            site_judge: None,
        };
        assert_eq!(
            BetaCalibrator::for_model(
                ProtocolKind::SystemOne,
                "12b",
                CalibrationDomain::Docs,
                Some(&ov)
            ),
            custom
        );
    }
}
