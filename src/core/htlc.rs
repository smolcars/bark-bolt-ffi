use std::collections::HashSet;

use anyhow::Context;
use ark::lightning::Preimage;
use ark::ProtocolEncoding;

use super::wallet::{parse_vtxo, Wallet};
use crate::{BarkError, BarkErrorCode};

pub(crate) fn parse_preimage(value: &str) -> Result<Preimage, BarkError> {
    value
        .parse()
        .map_err(|_| "expected a 32-byte hex preimage".into())
}

impl Wallet {
    pub async fn create_htlc(
        &self,
        amount_sats: u64,
        claim_pubkey: String,
        payment_hash: String,
        expiry_height: u32,
    ) -> Result<Vec<String>, BarkError> {
        let key = claim_pubkey.parse().context("invalid claim key")?;
        let hash = payment_hash.parse().context("invalid payment hash")?;
        self.inner.chain().invalidate_caches().await;
        let outputs = self
            .inner
            .create_htlc(
                bitcoin::Amount::from_sat(amount_sats),
                key,
                hash,
                expiry_height.into(),
            )
            .await?;
        Ok(outputs.iter().map(|v| v.serialize_hex()).collect())
    }

    pub async fn claim_htlc(
        &self,
        encoded_vtxos: Vec<String>,
        preimage: String,
        expected_amount_sats: u64,
    ) -> Result<Vec<crate::Vtxo>, BarkError> {
        let preimage = parse_preimage(&preimage)?;
        let vtxos = decode_claim(&encoded_vtxos, expected_amount_sats)?;
        self.inner.chain().invalidate_caches().await;
        let claimed = self.inner.claim_htlc(&vtxos, preimage).await?;
        Ok(claimed.into_iter().map(Into::into).collect())
    }
}

// The payer supplies the package out of band. A subset could have the
// correct policy but pay too little. Check the agreed sum before revealing
// the preimage. Bark checks signatures, key ownership and the shared policy.
fn decode_claim(encoded: &[String], expected: u64) -> Result<Vec<ark::Vtxo>, BarkError> {
    let mut seen = HashSet::new();
    let mut total = 0u64;
    let mut vtxos = Vec::with_capacity(encoded.len());
    for value in encoded {
        let v = parse_vtxo(value)?;
        if !seen.insert(v.id()) {
            return Err("duplicate HTLC VTXO".into());
        }
        total = total
            .checked_add(v.amount().to_sat())
            .context("HTLC amount overflow")?;
        vtxos.push(v);
    }
    if expected == 0 || total != expected {
        return Err(BarkError::typed(
            BarkErrorCode::InvalidAmount,
            "HTLC total does not match expected amount",
        ));
    }
    Ok(vtxos)
}
