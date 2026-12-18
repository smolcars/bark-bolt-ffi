use std::path::PathBuf;

use anyhow::Context;
use bitcoin::secp256k1::PublicKey;
use bitcoin::Amount;
use server_rpc::{protos, ServerConnection, TryFromBytes, MAX_NB_BOARD_FUNDING_INPUTS};

use super::prepared_onchain::WalletState;
use super::wallet::Wallet;
use crate::error::{BarkError, BarkErrorCode};
use crate::types::{self, BroadcastOutcome};

#[derive(Clone)]
pub(super) struct BoardPreparation {
    owner: PathBuf,
    user_pubkey: PublicKey,
    key_index: u32,
    exit_delta: bark_bitcoin_ext::BlockDelta,
    expiry_height: u32,
    scan_start: u32,
    gross: Amount,
    ark_fee: Amount,
    submission: BoardSubmission,
}

#[derive(Clone)]
enum BoardSubmission {
    Ready(Box<bark::BoardFundingSession>),
    /// Cosign was refused before Bark stored a board.
    Closed,
    /// Bark may have stored the board. Resubmitting could board twice.
    Uncertain,
    Submitted(Vec<String>),
}

impl BoardPreparation {
    pub(super) fn owns_checkpoint(&self, owner: Option<&std::path::Path>) -> bool {
        Some(self.owner.as_path()) == owner
            && matches!(
                self.submission,
                BoardSubmission::Submitted(_) | BoardSubmission::Uncertain
            )
    }
}

enum FundingStatus {
    Published,
    Unpublished,
    Closed,
}

async fn set_submission(
    onchain: &tokio::sync::RwLock<dyn bark::onchain::OnchainWalletTrait>,
    id: &str,
    submission: BoardSubmission,
) {
    let mut guard = onchain.write().await;
    let state = (&mut *guard as &mut dyn std::any::Any)
        .downcast_mut::<WalletState>()
        .expect("checked BDK wallet");
    let board = state
        .prepared
        .get_mut(id)
        .and_then(|entry| entry.board.as_mut())
        .expect("operation gate protects board");
    board.submission = submission;
}

fn unsupported() -> BarkError {
    BarkError::typed(
        BarkErrorCode::UnsupportedOperation,
        "prepared boarding requires the BDK onchain wallet and an Ark data directory",
    )
}

fn unavailable(message: &str) -> BarkError {
    BarkError::typed(BarkErrorCode::PreparedInputsUnavailable, message)
}

/// Bark's minimum: `board_psbt` refuses a board with this many blocks or fewer left.
fn min_board_lifetime(config: &bark::Config, info: &ark::ArkInfo) -> u32 {
    u32::from(config.vtxo_exit_margin) + info.required_board_confirmations as u32
}

fn board_fee(info: &ark::ArkInfo, gross: Amount) -> Result<Amount, BarkError> {
    if gross < info.min_board_amount {
        return Err(BarkError::typed(
            BarkErrorCode::BelowMinimumBoardAmount,
            "board output is below the server minimum",
        ));
    }
    let fee = info
        .fees
        .board
        .calculate(gross)
        .context("board fee overflow")?;
    let net =
        ark::fees::validate_and_subtract_fee_min_dust(gross, fee, bark_bitcoin_ext::P2TR_DUST)
            .map_err(|error| BarkError::typed(BarkErrorCode::Dust, format!("{error:#}")))?;
    if net < info.min_board_amount {
        return Err(BarkError::typed(
            BarkErrorCode::BelowMinimumBoardAmount,
            "board VTXO after fees is below the server minimum",
        ));
    }
    if [info.max_board_amount, info.max_vtxo_amount]
        .into_iter()
        .flatten()
        .any(|max| net > max)
    {
        return Err(BarkError::typed(
            BarkErrorCode::InvalidAmount,
            "board VTXO exceeds the server maximum",
        ));
    }
    Ok(fee)
}

fn check_board_service(info: &ark::ArkInfo, remote: &ark::ArkInfo) -> Result<(), BarkError> {
    if remote.server_pubkey != info.server_pubkey || remote.mailbox_pubkey != info.mailbox_pubkey {
        return Err("board service keys differ from the wallet's pinned server keys".into());
    }
    // The server pins its policy when issuing the nonce. Do not preview
    // using a stale quote or request a session we already know cannot match.
    if remote.fees.board != info.fees.board
        || remote.min_board_amount != info.min_board_amount
        || remote.max_board_amount != info.max_board_amount
        || remote.max_vtxo_amount != info.max_vtxo_amount
        || remote.vtxo_lifetime != info.vtxo_lifetime
        || remote.vtxo_exit_delta != info.vtxo_exit_delta
        || remote.required_board_confirmations != info.required_board_confirmations
    {
        return Err(BarkError::typed(
            BarkErrorCode::PreparedBoardChanged,
            "board terms changed; reconnect to the server and prepare again",
        ));
    }
    Ok(())
}

impl Wallet {
    // Bark's funding_address() persists a new key. A preview must leave the
    // wallet unchanged, so open only the server session with the peeked key.
    // Bark validates the PSBT and cosigns it at submission.
    async fn prepare_board_session(
        &self,
        info: &ark::ArkInfo,
        user_pubkey: PublicKey,
        expiry_height: u32,
    ) -> Result<bark::BoardFundingSession, BarkError> {
        let config = self.inner.config();
        let mut builder = ServerConnection::builder()
            .address(bark::url_with_default_https_scheme(&config.server_address))
            .network(info.network);
        if let Some(agent) = &config.user_agent {
            builder = builder.user_agent(agent);
        }
        let mut server = builder
            .connect()
            .await
            .context("connecting to board service")?;
        let remote = server.ark_info().await;
        check_board_service(info, &remote)?;
        let response = server
            .board_client
            .start_cosign_session(protos::Empty {})
            .await
            .context("starting board cosign session")?
            .into_inner();
        let ephemeral = PublicKey::from_bytes(&response.ephemeral_server_pubkey)
            .context("invalid board cosign key")?;
        let script = ark::board::funding_script_pubkey(
            user_pubkey,
            info.server_pubkey,
            ephemeral,
            expiry_height.into(),
        );
        let address = bitcoin::Address::from_script(&script, info.network)
            .context("invalid board funding script")?;
        bark::BoardFundingSession::try_from(&types::BoardFundingAddress {
            address: address.to_string(),
            user_pubkey: user_pubkey.to_string(),
            expiry_height,
            session: Some(types::BoardCosignSession {
                ephemeral_server_pubkey: ephemeral.to_string(),
                server_pub_nonce: hex::encode(response.ephemeral_server_pub_nonce),
            }),
        })
    }

    pub async fn prepare_board(
        &self,
        amount: types::OnchainSendAmount,
        fee_rate_sat_per_vb: u64,
        confirmed_only: bool,
        excluded_outpoints: Vec<types::OutPoint>,
    ) -> Result<types::PreparedBoard, BarkError> {
        let fee_rate = super::prepared_onchain::fee_rate(fee_rate_sat_per_vb)?;
        let owner = self.board_owner.clone().ok_or_else(unsupported)?;
        let onchain = self.inner.onchain().ok_or_else(unsupported)?;
        let _operation = super::prepared_onchain::operation_guard(Some(onchain.clone())).await;
        // Check the backend before any key or server operation.
        {
            let guard = onchain.read().await;
            if (&*guard as &dyn std::any::Any)
                .downcast_ref::<WalletState>()
                .is_none()
            {
                return Err(unsupported());
            }
        }
        // Lazy server initialization may pin keys in SQLite. Require those keys
        // before calling it so even an offline-created wallet gets no prepare writes.
        let properties = self.inner.properties().await?;
        if properties.server_pubkey.is_none() || properties.server_mailbox_pubkey.is_none() {
            return Err(BarkError::typed(
                BarkErrorCode::UnsupportedOperation,
                "sync the wallet to pin its Ark server keys before preparing a board",
            ));
        }
        let info = self.inner.require_ark_info().await?;
        if let types::OnchainSendAmount::Amount { amount_sats } = &amount {
            if *amount_sats == 0 || *amount_sats > Amount::MAX_MONEY.to_sat() {
                return Err(BarkError::typed(
                    BarkErrorCode::InvalidAmount,
                    "board amount is outside Bitcoin's money range",
                ));
            }
            board_fee(&info, Amount::from_sat(*amount_sats))?;
        }
        let (keypair, key_index) = self.inner.peek_next_keypair().await?;
        // Bark's default board expiry: `board_lifetime` capped at the server's VTXO lifetime.
        let lifetime = self.inner.config().board_lifetime.min(info.vtxo_lifetime);
        let min_lifetime = min_board_lifetime(self.inner.config(), &info);
        if u32::from(lifetime) <= min_lifetime {
            return Err(format!(
                "board lifetime of {} blocks must be more than {min_lifetime}",
                u32::from(lifetime)
            )
            .into());
        }
        self.inner.chain().invalidate_caches().await;
        let expiry = u32::from(self.inner.chain().tip().await?)
            .checked_add(u32::from(lifetime))
            .context("board expiry overflow")?;
        let funding = self
            .prepare_board_session(&info, keypair.public_key(), expiry)
            .await?;
        let address = funding.address().clone();
        let mut guard = onchain.write().await;
        let state = (&mut *guard as &mut dyn std::any::Any)
            .downcast_mut::<WalletState>()
            .ok_or_else(unsupported)?;
        let mut unavailable = state.pending_board_inputs().await?;
        // Unparseable or foreign outpoints cannot be selected anyway, so they are ignored.
        unavailable.extend(excluded_outpoints.iter().filter_map(|point| {
            Some(bitcoin::OutPoint::new(point.txid.parse().ok()?, point.vout))
        }));
        let prepared = state
            .prepare(address, amount, fee_rate, confirmed_only, &unavailable)
            .await?;
        // Failures after coin selection must release their process-local locks too.
        let checked = (|| {
            if prepared.inputs.len() > MAX_NB_BOARD_FUNDING_INPUTS {
                return Err(BarkError::typed(
                    BarkErrorCode::TooManyInputs,
                    format!("board funding exceeds the server's {MAX_NB_BOARD_FUNDING_INPUTS}-input limit"),
                ));
            }
            let gross = Amount::from_sat(prepared.amount_sats);
            let ark_fee = board_fee(&info, gross)?;
            Ok((gross, ark_fee))
        })();
        let (gross, ark_fee) = match checked {
            Ok(value) => value,
            Err(error) => {
                let entry = state
                    .prepared
                    .remove(&prepared.id)
                    .expect("new preparation");
                state.release_inputs(&entry.transaction);
                return Err(error);
            }
        };
        let scan_start = state.wallet.latest_checkpoint().height();
        state
            .prepared
            .get_mut(&prepared.id)
            .expect("new preparation")
            .board = Some(BoardPreparation {
            owner,
            scan_start,
            expiry_height: funding.expiry_height().to_u32(),
            user_pubkey: keypair.public_key(),
            key_index,
            exit_delta: info.vtxo_exit_delta,
            gross,
            ark_fee,
            submission: BoardSubmission::Ready(Box::new(funding)),
        });
        Ok(types::PreparedBoard {
            id: prepared.id,
            txid: prepared.txid,
            gross_sats: gross.to_sat(),
            net_sats: (gross - ark_fee).to_sat(),
            ark_fee_sats: ark_fee.to_sat(),
            onchain_fee_sats: prepared.fee_sats,
            vsize: prepared.vsize,
            inputs: prepared.inputs,
        })
    }

    // Cosign may have taken time and Bark may already have published. Never
    // treat a failed lookup as absent funding, especially at the deadline.
    async fn funding_status(
        &self,
        txid: bitcoin::Txid,
        expiry: u32,
        mut retry: bool,
    ) -> anyhow::Result<FundingStatus> {
        let chain = self.inner.chain();
        loop {
            chain.invalidate_caches().await;
            let status = chain.refresh_tx_status(txid).await?;
            if !matches!(status, bark_bitcoin_ext::TxStatus::NotFound) {
                return Ok(FundingStatus::Published);
            }
            let remaining = expiry.saturating_sub(chain.tip().await?.to_u32());
            if remaining <= u32::from(self.inner.config().vtxo_exit_margin)
                || !self.board_pending(txid).await?
            {
                // A concurrent sync can publish and finish the action between
                // the first lookup and the checkpoint read. Recheck before
                // telling the caller that the board closed without funding.
                return Ok(match chain.refresh_tx_status(txid).await? {
                    bark_bitcoin_ext::TxStatus::NotFound => FundingStatus::Closed,
                    _ => FundingStatus::Published,
                });
            }
            if !retry {
                return Ok(FundingStatus::Unpublished);
            }
            // Only Bark can publish. It reopens the durable action under its
            // lock, so even a tip rollback cannot resurrect a failed board.
            self.inner.sync_pending_boards().await?;
            retry = false;
        }
    }

    pub async fn submit_prepared_board(&self, id: String) -> Result<types::BoardResult, BarkError> {
        let onchain = self.inner.onchain().ok_or_else(unsupported)?;
        let _operation = super::prepared_onchain::operation_guard(Some(onchain.clone())).await;
        let (transaction, psbt, board, cache_recorded, confirmed_only) = {
            let mut guard = onchain.write().await;
            let state = (&mut *guard as &mut dyn std::any::Any)
                .downcast_mut::<WalletState>()
                .ok_or_else(unsupported)?;
            let entry = state.prepared.get(&id).ok_or_else(|| {
                BarkError::typed(
                    BarkErrorCode::PreparedTransactionNotFound,
                    "unknown prepared board id",
                )
            })?;
            let board = entry
                .board
                .as_ref()
                .filter(|board| Some(&board.owner) == self.board_owner.as_ref())
                .ok_or_else(|| {
                    BarkError::typed(
                        BarkErrorCode::PreparedTransactionNotFound,
                        "prepared id does not belong to this Ark wallet",
                    )
                })?
                .clone();
            if matches!(board.submission, BoardSubmission::Closed) {
                return Err(BarkError::typed(
                    BarkErrorCode::PreparedBoardChanged,
                    "board session consumed or expired; sync and discard",
                ));
            }
            if matches!(board.submission, BoardSubmission::Uncertain) {
                return Err(unavailable(
                    "an earlier submit may have recorded this board; sync, check pending boards \
                     and history, then discard",
                ));
            }
            if matches!(board.submission, BoardSubmission::Ready(_)) {
                let available: std::collections::HashSet<_> = state
                    .wallet
                    .list_unspent()
                    .into_iter()
                    .map(|output| output.outpoint)
                    .collect();
                let pending = state.pending_board_inputs().await?;
                if entry.transaction.input.iter().any(|input| {
                    !available.contains(&input.previous_output)
                        || pending.contains(&input.previous_output)
                }) {
                    return Err(unavailable("prepared board inputs are no longer available"));
                }
            }
            (
                entry.transaction.clone(),
                entry.psbt.clone(),
                board,
                entry.recorded,
                entry.confirmed_only,
            )
        };
        // Never decide to fund a board using cached tip or spentness data.
        self.inner.chain().invalidate_caches().await;
        // Check the chain as well as the local graph: another wallet can spend an
        // input while this wallet is idle. Scan only since its last synced tip.
        #[allow(deprecated)]
        let spends = self
            .inner
            .chain()
            .txs_spending_inputs(
                transaction
                    .input
                    .iter()
                    .map(|input| input.previous_output)
                    .collect::<Vec<_>>(),
                board.scan_start.into(),
            )
            .await?;
        if spends
            .map
            .values()
            .any(|(spender, _)| *spender != transaction.compute_txid())
        {
            return Err(unavailable(
                "prepared board inputs were spent by another transaction",
            ));
        }
        let txid = transaction.compute_txid().to_string();
        if matches!(
            self.inner
                .chain()
                .refresh_tx_status(transaction.compute_txid())
                .await?,
            bark_bitcoin_ext::TxStatus::NotFound
        ) {
            for input in &transaction.input {
                let status = self
                    .inner
                    .chain()
                    .refresh_tx_status(input.previous_output.txid)
                    .await?;
                match status {
                    bark_bitcoin_ext::TxStatus::NotFound => {
                        return Err(unavailable(
                            "prepared board parent transaction is no longer on the chain source",
                        ))
                    }
                    _ if confirmed_only
                        && matches!(board.submission, BoardSubmission::Ready(_))
                        && !matches!(status, bark_bitcoin_ext::TxStatus::Confirmed(_)) =>
                    {
                        return Err(unavailable("prepared board parent is no longer confirmed"))
                    }
                    bark_bitcoin_ext::TxStatus::Confirmed(_)
                        if self
                            .inner
                            .chain()
                            .outpoint_spent_confirmed(input.previous_output)
                            .await? =>
                    {
                        return Err(unavailable(
                            "prepared board input has a confirmed competing spend",
                        ))
                    }
                    _ => {}
                }
            }
        }
        let retry = matches!(board.submission, BoardSubmission::Submitted(_));
        let vtxo_ids = match board.submission {
            BoardSubmission::Submitted(ids) => ids,
            BoardSubmission::Closed | BoardSubmission::Uncertain => {
                unreachable!("checked under operation gate")
            }
            BoardSubmission::Ready(funding) => {
                let info = self.inner.require_ark_info().await?;
                if board_fee(&info, board.gross)? != board.ark_fee
                    || info.vtxo_exit_delta != board.exit_delta
                    || board
                        .expiry_height
                        .saturating_sub(self.inner.chain().tip().await?.into())
                        <= min_board_lifetime(self.inner.config(), &info)
                {
                    return Err(BarkError::typed(
                        BarkErrorCode::PreparedBoardChanged,
                        "board parameters changed or proposal expired; discard and prepare again",
                    ));
                }
                // A key can have been revealed by another operation after preparation.
                if self.inner.peek_keypair(board.key_index).await.is_err() {
                    let (stored, index) = self.inner.derive_store_next_keypair().await?;
                    if index != board.key_index || stored.public_key() != board.user_pubkey {
                        return Err(BarkError::typed(
                            BarkErrorCode::PreparedBoardChanged,
                            "board key changed; prepare again",
                        ));
                    }
                }
                // Mark the one-shot session consumed before the first await that
                // could request a cosign. Cancellation must not allow a retry.
                set_submission(&onchain, &id, BoardSubmission::Uncertain).await;
                // Keep transient locks until funding has been published and persisted.
                let pending = match self.inner.board_psbt(psbt, &funding).await {
                    Ok(pending) => pending,
                    Err(error) => {
                        let reason = format!("{error:#}");
                        // Bark writes the BOARD movement before its checkpoint, so an error can
                        // follow a partial record. A failed lookup counts as recorded.
                        let recorded = self
                            .board_recorded(transaction.compute_txid())
                            .await
                            .unwrap_or(true);
                        if !recorded {
                            set_submission(&onchain, &id, BoardSubmission::Closed).await;
                            return Ok(types::BoardResult {
                                txid,
                                broadcast: BroadcastOutcome::NotAttempted { reason },
                                vtxo_ids: Vec::new(),
                            });
                        }
                        return Ok(types::BoardResult {
                            txid,
                            broadcast: BroadcastOutcome::Uncertain { reason },
                            vtxo_ids: Vec::new(),
                        });
                    }
                };
                let ids: Vec<_> = pending.vtxos.iter().map(ToString::to_string).collect();
                set_submission(&onchain, &id, BoardSubmission::Submitted(ids.clone())).await;
                ids
            }
        };
        // Only record published funding. BDK can rebroadcast cached transactions
        // during a later sync, independently of Bark's funding deadline.
        let broadcast = match self
            .funding_status(transaction.compute_txid(), board.expiry_height, retry)
            .await
        {
            Ok(FundingStatus::Published) => BroadcastOutcome::Accepted,
            Ok(FundingStatus::Closed) => {
                return Err(BarkError::typed(
                    BarkErrorCode::PreparedBoardChanged,
                    "unpublished board expired or no longer pending; sync and discard",
                ));
            }
            Ok(FundingStatus::Unpublished) => BroadcastOutcome::Failed {
                reason: "board accepted but funding is absent from the network; sync pending boards or retry submit".into(),
            },
            Err(error) => BroadcastOutcome::Uncertain {
                reason: format!("{error:#}"),
            },
        };
        if !cache_recorded && matches!(broadcast, BroadcastOutcome::Accepted) {
            let mut guard = onchain.write().await;
            let state = (&mut *guard as &mut dyn std::any::Any)
                .downcast_mut::<WalletState>()
                .ok_or_else(unsupported)?;
            if let Err(error) = state.record_board_funding(&id, &transaction).await {
                // Bark has already attempted broadcast and durably accepted the board.
                // Keep its locks until a retry can commit the funding graph as well.
                return Ok(types::BoardResult { txid, vtxo_ids, broadcast: BroadcastOutcome::Failed { reason: format!("board accepted but funding cache write failed; retry submit: {error:#}") } });
            }
        }
        Ok(types::BoardResult {
            txid,
            broadcast,
            vtxo_ids,
        })
    }

    async fn board_pending(&self, txid: bitcoin::Txid) -> anyhow::Result<bool> {
        Ok(self
            .inner
            .pending_boards()
            .await?
            .iter()
            .any(|board| board.funding_tx.compute_txid() == txid))
    }

    /// Whether Bark stored a pending board or BOARD movement for this funding txid.
    async fn board_recorded(&self, txid: bitcoin::Txid) -> anyhow::Result<bool> {
        if self.board_pending(txid).await? {
            return Ok(true);
        }
        Ok(self.inner.history().await?.iter().any(|movement| {
            movement
                .metadata
                .get("chain_anchor")
                .and_then(|anchor| serde_json::from_value::<bitcoin::OutPoint>(anchor.clone()).ok())
                .is_some_and(|anchor| anchor.txid == txid)
        }))
    }

    pub async fn discard_prepared_board(&self, id: String) -> Result<(), BarkError> {
        let onchain = self.inner.onchain().ok_or_else(unsupported)?;
        let _operation = super::prepared_onchain::operation_guard(Some(onchain.clone())).await;
        let mut guard = onchain.write().await;
        let state = (&mut *guard as &mut dyn std::any::Any)
            .downcast_mut::<WalletState>()
            .ok_or_else(unsupported)?;
        let entry = state
            .prepared
            .get(&id)
            .filter(|entry| {
                entry
                    .board
                    .as_ref()
                    .is_some_and(|board| Some(&board.owner) == self.board_owner.as_ref())
            })
            .ok_or_else(|| {
                BarkError::typed(
                    BarkErrorCode::PreparedTransactionNotFound,
                    "unknown prepared board id",
                )
            })?;
        if !entry.recorded
            && entry
                .board
                .as_ref()
                .is_some_and(|board| matches!(board.submission, BoardSubmission::Submitted(_)))
        {
            // A failed action releases all reservations, even when a competing
            // spend prevents submit from validating the original inputs.
            let txid = entry.transaction.compute_txid();
            if self.board_pending(txid).await?
                || !matches!(
                    self.inner.chain().refresh_tx_status(txid).await?,
                    bark_bitcoin_ext::TxStatus::NotFound
                )
            {
                return Err(BarkError::typed(
                    BarkErrorCode::Persistence,
                    "board accepted but funding not recorded; retry submit before discarding",
                ));
            }
        }
        if !entry.recorded {
            let transaction = entry.transaction.clone();
            state.release_inputs(&transaction);
        }
        state.prepared.remove(&id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_board_session_rejects_stale_terms_before_requesting_a_nonce() {
        if std::env::var("BARK_REGTEST").as_deref() != Ok("1") {
            return;
        }
        crate::ffi::runtime::TOKIO_RT.block_on(async {
            let server = ServerConnection::builder()
                .address(crate::ffi::regtest_url("ARK_PORT", "3635"))
                .network(bitcoin::Network::Regtest)
                .connect()
                .await
                .unwrap();
            let remote = server.ark_info().await;
            check_board_service(&remote, &remote).unwrap();
            let mut stale = remote.clone();
            stale.fees.board.base_fee += Amount::ONE_SAT;
            assert_eq!(
                check_board_service(&stale, &remote).unwrap_err().code,
                BarkErrorCode::PreparedBoardChanged
            );
            let mut stale = remote.clone();
            stale.min_board_amount += Amount::ONE_SAT;
            assert_eq!(
                check_board_service(&stale, &remote).unwrap_err().code,
                BarkErrorCode::PreparedBoardChanged
            );
        });
    }
}
