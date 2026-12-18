//! Namespace-level functions for Bark FFI

use anyhow::Context;
use bark::ark;
use bip39::Mnemonic;

use crate::error::BarkError;

/// Generate a new 12-word BIP39 mnemonic
#[boltffi::export]
pub fn generate_mnemonic() -> Result<String, BarkError> {
    let mnemonic = Mnemonic::generate(12).context("Failed to generate mnemonic")?;
    Ok(mnemonic.to_string())
}

/// Validate a BIP39 mnemonic phrase
#[boltffi::export]
pub fn validate_mnemonic(mnemonic: String) -> Result<bool, BarkError> {
    match Mnemonic::parse(mnemonic.trim()) {
        Ok(_) => Ok(true),
        Err(_) => Ok(false),
    }
}

/// Validate an Ark address (basic format check only)
///
/// This only validates the format of the address, not whether it belongs
/// to a specific Ark server. For full validation against a connected server,
/// use Wallet::validate_arkoor_address() instead.
#[boltffi::export]
pub fn validate_ark_address(address: String) -> Result<bool, BarkError> {
    match address.parse::<ark::Address>() {
        Ok(_) => Ok(true),
        Err(_) => Ok(false),
    }
}

/// Inspect a signed BOLT11 invoice offline. Check the expiry and use the
/// paying wallet's parse_payment_request to validate the network.
#[boltffi::export]
pub fn decode_bolt11_invoice(invoice: String) -> Result<crate::Bolt11InvoiceDetails, BarkError> {
    let invoice: ark::lightning::Bolt11Invoice =
        invoice.trim().parse().context("invalid BOLT11 invoice")?;
    Ok((&invoice).into())
}

/// Extract a signed transaction from a PSBT
///
/// Takes a base64-encoded PSBT and extracts the final signed transaction.
/// This is useful after signing a PSBT (e.g., from drain_exits) before broadcasting.
///
/// # Arguments
///
/// * `psbt_base64` - Base64-encoded PSBT string
///
/// # Returns
///
/// Hex-encoded signed transaction ready for broadcasting
#[boltffi::export]
pub fn extract_tx_from_psbt(psbt_base64: String) -> Result<String, BarkError> {
    use bitcoin::consensus::encode::serialize_hex;
    use bitcoin::psbt::Psbt;
    use std::str::FromStr;

    let psbt = Psbt::from_str(&psbt_base64).context("invalid PSBT")?;

    crate::core::ensure_psbt_finalized(&psbt, &psbt)?;
    let tx = psbt.extract_tx().context("Failed to extract transaction")?;

    Ok(serialize_hex(&tx))
}

/// Default for `Config.vtxo_key_gap_limit`: the run of consecutive unused
/// seed-derived VTXO key indices a scan crosses before concluding a VTXO
/// isn't ours.
#[boltffi::export]
pub fn default_vtxo_key_gap_limit() -> u32 {
    bark::DEFAULT_VTXO_KEY_GAP_LIMIT
}

/// Largest value `Config.vtxo_key_gap_limit` (or an import/recovery
/// `gap_limit` override) accepts. A scan that matches nothing runs the limit
/// to its end, so an unbounded limit is unbounded work.
#[boltffi::export]
pub fn max_vtxo_key_gap_limit() -> u32 {
    bark::MAX_VTXO_KEY_GAP_LIMIT
}

/// Decode hex or standard base64 without a wallet, database or network access.
/// State is Unknown and registered is false because neither fact is encoded.
#[boltffi::export]
pub fn decode_vtxo(hex_or_base64: String) -> Result<crate::Vtxo, BarkError> {
    Ok(crate::core::wallet::parse_vtxo(&hex_or_base64)?.into())
}

/// Inspect the genesis of a full VTXO locally, including after an HTLC spend.
#[boltffi::export]
pub fn has_script_arkoor_genesis(hex_or_base64: String) -> Result<bool, BarkError> {
    Ok(crate::core::wallet::parse_vtxo(&hex_or_base64)?.has_script_arkoor_genesis())
}

/// Parse an Ark address locally. The user pubkey is absent for policies without one.
#[boltffi::export]
pub fn parse_ark_address(address: String) -> Result<crate::ParsedArkAddress, BarkError> {
    let address: ark::Address = address.parse().context("invalid Ark address")?;
    Ok(crate::ParsedArkAddress {
        ark_id: address.ark_id().to_string(),
        user_pubkey: address.policy().user_pubkey().map(|key| key.to_string()),
        is_testnet: address.is_testnet(),
    })
}

/// A random HTLC preimage. Keep it secret until claiming.
#[boltffi::export]
pub fn generate_preimage() -> String {
    ark::lightning::Preimage::random().to_string()
}

/// The payment hash to share with the payer, as 32 bytes in hex.
#[boltffi::export]
pub fn payment_hash_for_preimage(preimage: String) -> Result<String, BarkError> {
    Ok(crate::core::htlc::parse_preimage(&preimage)?
        .compute_payment_hash()
        .to_string())
}
