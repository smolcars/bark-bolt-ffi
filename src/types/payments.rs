use bark::actions::{
    arkoor_receive,
    htlc::{receive, send},
};
use serde::{Deserialize, Serialize};

/// Signed BOLT11 fields. Amountless invoices leave both amounts absent.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[boltffi::data]
pub struct Bolt11InvoiceDetails {
    pub payment_hash: String,
    pub amount_msat: Option<u64>,
    /// The millisatoshi amount rounded up to whole sats.
    pub amount_sats: Option<u64>,
    pub description: Option<String>,
    pub description_hash: Option<String>,
    pub payee_pubkey: String,
    /// Unix seconds.
    pub created_at: u64,
    /// Absolute Unix seconds.
    pub expires_at: u64,
}

impl From<&ark::lightning::Bolt11Invoice> for Bolt11InvoiceDetails {
    fn from(invoice: &ark::lightning::Bolt11Invoice) -> Self {
        use lightning_invoice::Bolt11InvoiceDescriptionRef;

        let (description, description_hash) = match invoice.description() {
            Bolt11InvoiceDescriptionRef::Direct(text) => (Some(text.to_string()), None),
            Bolt11InvoiceDescriptionRef::Hash(hash) => (None, Some(hash.0.to_string())),
        };
        let amount_msat = invoice.amount_milli_satoshis();
        let created_at = invoice.duration_since_epoch().as_secs();
        Self {
            payment_hash: invoice.payment_hash().to_string(),
            amount_msat,
            amount_sats: amount_msat.map(|msat| msat.div_ceil(1_000)),
            description,
            description_hash,
            payee_pubkey: invoice.get_payee_pub_key().to_string(),
            created_at,
            expires_at: created_at.saturating_add(invoice.expiry_time().as_secs()),
        }
    }
}

/// Two-user HTLC policy. The contract expiry is distinct from the VTXO expiry.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[boltffi::data]
pub struct HtlcPolicy {
    pub claim_pubkey: String,
    pub refund_pubkey: String,
    pub payment_hash: String,
    pub expiry_height: u32,
    pub claim_exit_delta: u32,
}

impl From<&ark::vtxo::HtlcVtxoPolicy> for HtlcPolicy {
    fn from(p: &ark::vtxo::HtlcVtxoPolicy) -> Self {
        Self {
            claim_pubkey: p.claim_pubkey.to_string(),
            refund_pubkey: p.refund_pubkey.to_string(),
            payment_hash: p.payment_hash.to_string(),
            expiry_height: p.htlc_expiry.into(),
            claim_exit_delta: p.claim_exit_delta.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[boltffi::data]
pub enum HtlcSendPhase {
    Cosigning,
    Registration,
    Storing,
    AwaitingSettlement,
    Refunding,
    Exiting,
}

#[derive(Clone, Debug)]
#[boltffi::data]
pub struct PendingHtlcSend {
    pub id: String,
    pub phase: HtlcSendPhase,
    pub amount_sats: u64,
    pub policy: HtlcPolicy,
    pub input_vtxo_ids: Vec<String>,
    pub movement_id: Option<u32>,
    /// Available for export via vtxoEncoded once Bark stores the HTLC.
    pub htlc_vtxo_ids: Vec<String>,
}

impl From<send::HtlcSend> for PendingHtlcSend {
    fn from(s: send::HtlcSend) -> Self {
        use send::Progress as P;
        use HtlcSendPhase as Phase;
        let (phase, movement) = match &s.progress {
            P::Cosigning => (Phase::Cosigning, None),
            P::Registration { movement_id, .. } => (Phase::Registration, Some(movement_id)),
            P::Storing { movement_id, .. } => (Phase::Storing, Some(movement_id)),
            P::AwaitingSettlement(h) => (Phase::AwaitingSettlement, Some(&h.movement_id)),
            P::Refunding { htlc, .. } => (Phase::Refunding, Some(&htlc.movement_id)),
            P::Exiting { htlc, .. } => (Phase::Exiting, Some(&htlc.movement_id)),
        };
        Self {
            id: s.id(),
            phase,
            amount_sats: s.amount.to_sat(),
            policy: HtlcPolicy {
                claim_pubkey: s.claim_pubkey.to_string(),
                refund_pubkey: s.refund_pubkey.to_string(),
                payment_hash: s.payment_hash.to_string(),
                expiry_height: s.htlc_expiry.into(),
                claim_exit_delta: s.claim_exit_delta.into(),
            },
            input_vtxo_ids: s.input_vtxo_ids.iter().map(ToString::to_string).collect(),
            movement_id: movement.map(|id| id.0),
            htlc_vtxo_ids: s
                .htlc()
                .map(|h| h.vtxo_ids.iter().map(ToString::to_string).collect())
                .unwrap_or_default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[boltffi::data]
pub enum HtlcReceivePhase {
    Claiming,
    Exiting,
}

#[derive(Clone, Debug)]
#[boltffi::data]
pub struct PendingHtlcReceive {
    pub id: String,
    pub payment_hash: String,
    pub htlc_vtxo_ids: Vec<String>,
    pub phase: HtlcReceivePhase,
}

impl From<receive::HtlcReceive> for PendingHtlcReceive {
    fn from(r: receive::HtlcReceive) -> Self {
        Self {
            id: r.id,
            payment_hash: r.preimage.compute_payment_hash().to_string(),
            htlc_vtxo_ids: r.htlc_vtxo_ids.iter().map(ToString::to_string).collect(),
            phase: match r.progress {
                receive::Progress::Claiming => HtlcReceivePhase::Claiming,
                receive::Progress::Exiting => HtlcReceivePhase::Exiting,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[boltffi::data]
pub enum ArkoorReceivePhase {
    Received,
    Registering,
    Settling,
}

/// The received package can include invalid or lost inputs. Only Bark's
/// balance after registration determines spendability.
#[derive(Clone, Debug)]
#[boltffi::data]
pub struct PendingArkoorReceive {
    pub id: String,
    pub phase: ArkoorReceivePhase,
    pub vtxo_ids: Vec<String>,
    pub invalid: Vec<String>,
    pub registered: Vec<String>,
    pub lost: Vec<String>,
}

impl From<arkoor_receive::ArkoorReceive> for PendingArkoorReceive {
    fn from(r: arkoor_receive::ArkoorReceive) -> Self {
        use arkoor_receive::Progress;
        let (phase, resolution) = match r.progress {
            Progress::Received => (ArkoorReceivePhase::Received, Default::default()),
            Progress::Registering(res) => (ArkoorReceivePhase::Registering, res),
            Progress::Settling(res) => (ArkoorReceivePhase::Settling, res),
        };
        Self {
            id: r.id,
            phase,
            vtxo_ids: r.vtxos.iter().map(|v| v.id().to_string()).collect(),
            invalid: resolution.invalid.iter().map(ToString::to_string).collect(),
            registered: resolution
                .registered
                .iter()
                .map(ToString::to_string)
                .collect(),
            lost: resolution.lost.iter().map(ToString::to_string).collect(),
        }
    }
}
