use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;

macro_rules! string_enum {
    ($name:ident { $($variant:ident => $wire:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $wire)] $variant),+
        }
        impl $name {
            pub fn as_str(&self) -> &'static str {
                match self { $(Self::$variant => $wire),+ }
            }
            pub fn all() -> &'static [Self] {
                &[$(Self::$variant),+]
            }
        }
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
        impl FromStr for $name {
            type Err = CoreError;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                $(if s == $wire { return Ok(Self::$variant); })+
                Err(CoreError::InvalidInput(format!("unknown {} value '{}'", stringify!($name), s)))
            }
        }
    };
}

string_enum!(TimePrecision {
    Instant => "instant", Second => "second", Minute => "minute", Hour => "hour",
    Day => "day", Month => "month", Year => "year",
});

string_enum!(TrustTier {
    OwnerVerified => "owner_verified",
    AuthoritativeSystem => "authoritative_system",
    TrustedFirstParty => "trusted_first_party",
    VerifiedTool => "verified_tool",
    PeerAgent => "peer_agent",
    ExternalUntrusted => "external_untrusted",
});

string_enum!(SourceKind {
    UserDirect => "user_direct",
    ToolVerified => "tool_verified",
    SystemOfRecord => "system_of_record",
    AssistantInferred => "assistant_inferred",
    PeerAgent => "peer_agent",
    ExternalDoc => "external_doc",
    WebUntrusted => "web_untrusted",
});

string_enum!(Modality {
    Actual => "actual", Planned => "planned", Hypothetical => "hypothetical", Reported => "reported",
});

string_enum!(Polarity {
    Positive => "positive", Negative => "negative",
});

string_enum!(AssertionStatus {
    Active => "active",
    Corroborated => "corroborated",
    Contested => "contested",
    Disputed => "disputed",
    Superseded => "superseded",
    Retracted => "retracted",
    Candidate => "candidate",
});

string_enum!(ProcedureStatus {
    Candidate => "candidate",
    Validating => "validating",
    Shadow => "shadow",
    Active => "active",
    Deprecated => "deprecated",
    Rejected => "rejected",
    Quarantined => "quarantined",
});

string_enum!(RiskTier {
    ReadOnly => "read_only",
    StateChanging => "state_changing",
    ExternalComm => "external_comm",
    Privileged => "privileged",
});

string_enum!(ProcedureKind {
    Case => "case", Rule => "rule", Workflow => "workflow", SkillPackage => "skill_package",
});

string_enum!(MountMode {
    LiveRo => "live_ro", LiveRw => "live_rw", Snapshot => "snapshot", Fork => "fork", Overlay => "overlay",
});

string_enum!(Consistency {
    Strict => "strict",
    SessionCausal => "session_causal",
    PerSpaceSnapshot => "per_space_snapshot",
    Eventual => "eventual",
});

string_enum!(IdentityPolicy {
    ProvenancePreserve => "provenance_preserve",
    PersonaTransfer => "persona_transfer",
});

string_enum!(BindingStatus {
    Compatible => "compatible",
    NeedsBinding => "needs_binding",
    Incompatible => "incompatible",
    Unverified => "unverified",
});

string_enum!(Cardinality {
    OnePerScope => "one_per_scope", Many => "many",
});

string_enum!(TemporalKind {
    State => "state", Event => "event",
});

string_enum!(AuthorityPolicy {
    PreferSubjectStatement => "prefer_subject_statement",
    PreferAuthoritativeSource => "prefer_authoritative_source",
    PreferDirectObservation => "prefer_direct_observation",
    PreferVerifiedOutcome => "prefer_verified_outcome",
    LatestVerifiedSameTier => "latest_verified_same_tier",
});

string_enum!(ScopeName {
    Read => "memory:read",
    Write => "memory:write",
    Policy => "memory:policy",
    Export => "memory:export",
    Grant => "memory:grant",
    Erase => "memory:erase",
    Admin => "memory:admin",
});

pub fn is_valid_principal_ref(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 128 || !bytes[0].is_ascii_alphabetic() {
        return false;
    }
    bytes[1..].iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'-'))
}

pub fn default_source_trust_tier(source: SourceKind) -> TrustTier {
    match source {
        SourceKind::UserDirect => TrustTier::OwnerVerified,
        SourceKind::SystemOfRecord => TrustTier::AuthoritativeSystem,
        SourceKind::ToolVerified => TrustTier::VerifiedTool,
        SourceKind::AssistantInferred => TrustTier::PeerAgent,
        SourceKind::PeerAgent => TrustTier::PeerAgent,
        SourceKind::ExternalDoc | SourceKind::WebUntrusted => TrustTier::ExternalUntrusted,
    }
}

pub fn is_canonical_uuid_lower(s: &str) -> bool {
    uuid::Uuid::try_parse(s).map(|u| u.to_string() == s).unwrap_or(false)
}

pub fn trust_tier_rank(t: TrustTier) -> u8 {
    match t {
        TrustTier::OwnerVerified => 60,
        TrustTier::AuthoritativeSystem => 55,
        TrustTier::TrustedFirstParty => 45,
        TrustTier::VerifiedTool => 50,
        TrustTier::PeerAgent => 20,
        TrustTier::ExternalUntrusted => 5,
    }
}
