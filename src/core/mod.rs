pub(crate) mod htlc;
pub mod notification;
pub mod onchain;
mod prepared_board;
mod prepared_onchain;
pub mod wallet;

use anyhow::Context;

use crate::error::BarkError;

/// A final field can be present but empty. Check the required unlocking
/// data for known scripts without attempting to verify signatures. Use the
/// original funding information when a signer strips the PSBT metadata.
pub(crate) fn ensure_psbt_finalized(
    signed: &bitcoin::Psbt,
    original: &bitcoin::Psbt,
) -> anyhow::Result<()> {
    let funding = original
        .iter_funding_utxos()
        .zip(signed.iter_funding_utxos());
    for (index, (input, (prior, current))) in signed.inputs.iter().zip(funding).enumerate() {
        let sig = input.final_script_sig.as_ref();
        let witness = input.final_script_witness.as_ref();
        let has_witness = witness.is_some_and(|w| !w.is_empty());
        let finalized = match prior.or(current).map(|out| &out.script_pubkey) {
            Ok(script) if script.is_p2wpkh() || script.is_p2wsh() || script.is_p2tr() => {
                has_witness
            }
            Ok(script) if script.is_p2sh() => {
                // Finalizers can clear PSBT_IN_REDEEM_SCRIPT. The last push
                // must still reveal the redeem script committed by the UTXO.
                let last = sig.and_then(|s| s.instructions().last());
                if let Some(Ok(bitcoin::script::Instruction::PushBytes(bytes))) = last {
                    let redeem = bitcoin::Script::from_bytes(bytes.as_bytes());
                    redeem.to_p2sh() == *script
                        && (has_witness || !(redeem.is_p2wpkh() || redeem.is_p2wsh()))
                } else {
                    false
                }
            }
            Ok(script) if script.is_p2pkh() || script.is_p2pk() => {
                sig.is_some_and(|s| !s.is_empty())
            }
            // Other scripts, including bare OP_TRUE and anchors, can require
            // no unlocking data. Keep Bark's explicit final-marker rule.
            _ => sig.is_some() || witness.is_some(),
        };
        anyhow::ensure!(
            finalized,
            "PSBT is not finalized: input {index} lacks a required final scriptSig or witness"
        );
    }
    Ok(())
}

/// Parse a Bitcoin address and require it to belong to `network`.
///
/// `assume_checked` would discard the network, and `script_pubkey` derives
/// from the payload alone, so a wrong-network address still builds a valid
/// output on the wallet's real network, paying a key nobody meant to use there.
pub(crate) fn parse_address(
    address: &str,
    network: bitcoin::Network,
) -> Result<bitcoin::Address, BarkError> {
    let parsed = address
        .trim()
        .parse::<bitcoin::Address<bitcoin::address::NetworkUnchecked>>()
        .context("invalid bitcoin address")?;

    parsed
        .require_network(network)
        .with_context(|| format!("bitcoin address is not valid on {}", network))
        .map_err(BarkError::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::Network;

    /// Mainnet vs the testnet family is the split a user actually hits.
    const MAINNET_P2WPKH: &str = "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4";
    const REGTEST_P2WPKH: &str = "bcrt1qw508d6qejxtdg4y5r3zarvary0c5xw7kygt080";

    #[test]
    fn accepts_an_address_for_the_wallets_network() {
        let addr = parse_address(MAINNET_P2WPKH, Network::Bitcoin).unwrap();
        assert_eq!(addr.to_string(), MAINNET_P2WPKH);
    }

    #[test]
    fn surrounding_whitespace_is_tolerated() {
        let addr = parse_address(&format!("  {}\n", MAINNET_P2WPKH), Network::Bitcoin).unwrap();
        assert_eq!(addr.to_string(), MAINNET_P2WPKH);
    }

    #[test]
    fn refuses_an_address_from_another_network() {
        let err = parse_address(REGTEST_P2WPKH, Network::Bitcoin)
            .expect_err("a regtest address must not be accepted by a mainnet wallet");
        assert!(err.message().contains("not valid on"), "{}", err.message());

        let err = parse_address(MAINNET_P2WPKH, Network::Regtest)
            .expect_err("a mainnet address must not be accepted by a regtest wallet");
        assert!(err.message().contains("not valid on"), "{}", err.message());
    }

    /// The old path turned a regtest address into a spendable mainnet script.
    #[test]
    fn a_wrong_network_address_no_longer_yields_a_spendable_script() {
        let leaked = REGTEST_P2WPKH
            .parse::<bitcoin::Address<bitcoin::address::NetworkUnchecked>>()
            .unwrap()
            .assume_checked()
            .script_pubkey();
        assert!(leaked.is_p2wpkh(), "old path produced a spendable script");
        assert!(parse_address(REGTEST_P2WPKH, Network::Bitcoin).is_err());
    }

    #[test]
    fn refuses_a_malformed_address() {
        let err = parse_address("not-an-address", Network::Bitcoin)
            .expect_err("a malformed address should be refused");
        assert!(
            err.message().contains("invalid bitcoin address"),
            "{}",
            err.message()
        );
    }
}
pub mod state_changes;
