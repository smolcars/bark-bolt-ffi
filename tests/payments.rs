#[path = "support/board.rs"]
mod board;

use bark_bolt_ffi::wallet::WalletOpenArgs;
use bark_bolt_ffi::{
    generate_mnemonic, BarkError, BarkErrorCode, Bip321UriOptions, Config, LightningSendOptions,
    LightningSendStatus, Network, OnchainWallet, PaymentMethodParsingError, PaymentResult,
    RoundFlowKind, ServerStatusAdoption, VtxoState, Wallet,
};

fn regtest(args: &[&str]) -> String {
    let output = std::process::Command::new("bash")
        .arg("scripts/ark-dev.sh")
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}

fn json(args: &[&str]) -> serde_json::Value {
    serde_json::from_str(&regtest(args)).unwrap()
}

fn config() -> Config {
    let port = |name: &str, default: &str| std::env::var(name).unwrap_or(default.into());
    serde_json::from_value(serde_json::json!({
        "server_address": format!("http://127.0.0.1:{}", port("ARK_PORT", "3635")),
        "bitcoind_address": format!("http://127.0.0.1:{}", port("BITCOIN_PORT", "19443")),
        "bitcoind_user": "second", "bitcoind_pass": "ark",
    }))
    .unwrap()
}

fn args(datadir: &std::path::Path) -> WalletOpenArgs {
    WalletOpenArgs {
        run_daemon: false,
        datadir: datadir.to_str().unwrap().into(),
        create_if_not_exists: true,
        create_without_server: false,
        skip_recovery: true,
    }
}

fn paid(status: &LightningSendStatus) -> bool {
    matches!(status, LightningSendStatus::Paid { .. })
}

#[test]
fn live_payment_requests_lightning_options_and_movement_ids() {
    if std::env::var("BARK_REGTEST").as_deref() != Ok("1") {
        return;
    }
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let directory = tempfile::tempdir().unwrap();
        let mnemonic = generate_mnemonic().unwrap();
        let datadir = directory.path().join("sender");
        let onchain = OnchainWallet::default(
            Network::Regtest,
            mnemonic.clone(),
            config(),
            datadir.to_str().unwrap().into(),
        )
        .await
        .unwrap();
        let wallet = Wallet::open_with_onchain(
            Network::Regtest,
            mnemonic,
            config(),
            args(&datadir),
            &onchain,
        )
        .await
        .unwrap();
        let recipient = Wallet::open(
            Network::Regtest,
            generate_mnemonic().unwrap(),
            config(),
            args(&directory.path().join("recipient")),
        )
        .await
        .unwrap();
        regtest(&["send-to", &onchain.new_address().await.unwrap(), "0.01"]);
        onchain.sync().await.unwrap();
        wallet.board_amount(500_000).await.unwrap();
        regtest(&["generate", "6"]);
        board::sync_until_registered(&wallet).await;

        let info = wallet.debug_info().await.unwrap();
        assert!(matches!(info.network, Network::Regtest));
        assert_eq!(info.mailbox_id, wallet.mailbox_identifier().unwrap());
        assert!(info.vtxo_xpub.starts_with("tpub"), "{}", info.vtxo_xpub);

        let garbage = wallet
            .parse_payment_request("not a payment".into())
            .await
            .unwrap_err();
        assert_eq!(garbage.code, BarkErrorCode::InvalidPaymentRequest);
        let mainnet = wallet
            .parse_payment_request("bc1qar0srrr7xfkvy5l643lydnw9re59gtzzwf5mdq".into())
            .await
            .unwrap();
        assert_eq!(
            mainnet.options[0].errors,
            [PaymentMethodParsingError::NetworkMismatch]
        );
        assert!(mainnet.default_option.is_none());
        // Since Bark 0.8.1 a fiat-priced BOLT12 offer parses with an unknown amount.
        let usd_offer = "lno1qcp4256ypqpq86q2qe3k7enxv4j3vggz0xlxvlhemja6c4dqv22uapctqupfhlxm9h8z3k2e72q4k9hcz7vq";
        let offer = wallet.parse_payment_request(usd_offer.into()).await.unwrap();
        assert_eq!(offer.amount_sats, None);
        assert!(offer.options[0].requires_amount);
        let error = wallet
            .parse_payment_request("bitcoin:?sp=x".into())
            .await
            .unwrap_err();
        assert_eq!(error.code, BarkErrorCode::InvalidPaymentRequest);

        // Ark: send_payment and send_arkoor_payment both return their history entry.
        let target = recipient.new_address().await.unwrap();
        let ark = wallet
            .parse_payment_request(format!(" {target}\n"))
            .await
            .unwrap();
        let option = ark.default_option.unwrap();
        assert_eq!(option.method.method_type, "ark");
        assert!(option.errors.is_empty() && option.requires_amount && !option.supports_comment);
        let fee = wallet
            .estimate_payment_fee(option.method.clone(), 10_000)
            .await
            .unwrap();
        assert_eq!(fee.gross_amount_sats, 10_000 + fee.fee_sats);
        let PaymentResult::Ark { movement_id } = wallet
            .send_payment(option.method, Some(10_000), None, None)
            .await
            .unwrap()
        else {
            panic!("expected an Ark payment");
        };
        let direct = wallet
            .send_arkoor_payment(target.clone(), 5_000)
            .await
            .unwrap();
        assert_ne!(direct, movement_id);
        let history = wallet.history().await.unwrap();
        for (id, sats) in [(movement_id, 10_000), (direct, 5_000)] {
            let movement = history.iter().find(|m| m.id == id).unwrap();
            assert_eq!(movement.sent_to_addresses[0].payment_method.value, target);
            assert_eq!(movement.sent_to_addresses[0].amount_sats, sats);
        }

        // BIP 321 from a wallet without onchain wallet: Ark and BOLT11 only.
        let uri = recipient
            .bip321_uri(Some(Bip321UriOptions {
                amount_sats: Some(3_000),
                label: Some("coffee".into()),
                ..Default::default()
            }))
            .await
            .unwrap();
        assert!(uri.onchain_address.is_none());
        let invoice = uri.invoice.unwrap();
        assert_eq!(invoice.amount_sats, 3_000);
        let details = bark_bolt_ffi::decode_bolt11_invoice(format!(" {}\n", invoice.invoice)).unwrap();
        assert_eq!(details.payment_hash, invoice.payment_hash);
        assert_eq!(details.amount_msat, Some(3_000_000));
        assert_eq!(details.amount_sats, Some(invoice.amount_sats));
        assert_eq!(details.expires_at, invoice.expires_at as u64);
        assert_eq!(details.payee_pubkey.len(), 66);
        recipient
            .lightning_receive_state(invoice.payment_hash.clone())
            .await
            .unwrap();
        let request = wallet.parse_payment_request(uri.uri.clone()).await.unwrap();
        assert_eq!(request.amount_sats, Some(3_000));
        assert_eq!(request.label.as_deref(), Some("coffee"));
        let types: Vec<_> = request
            .options
            .iter()
            .map(|o| o.method.method_type.as_str())
            .collect();
        assert_eq!(types, ["invoice", "ark"]);
        assert!(request.options.iter().all(|o| o.errors.is_empty()));
        assert_eq!(
            request.default_option.as_ref().unwrap().method.value,
            uri.ark_address.unwrap()
        );
        let fees = wallet
            .estimate_payment_fees(request.clone(), None)
            .await
            .unwrap();
        assert_eq!(fees.len(), 2);
        assert!(fees[0].fee.gross_amount_sats <= fees[1].fee.gross_amount_sats);

        // Onchain address derived before the invoice's server call, then added.
        let full = wallet
            .bip321_uri(Some(Bip321UriOptions {
                amount_sats: Some(2_500),
                ..Default::default()
            }))
            .await
            .unwrap();
        assert!(full.ark_address.is_some() && full.invoice.is_some());
        let address = full.onchain_address.unwrap();
        assert!(full.uri.contains(&format!("tb={address}")), "{}", full.uri);
        let parsed = wallet.parse_payment_request(full.uri).await.unwrap();
        assert!(parsed.options.iter().any(|o| o.method.value == address));
        let only_onchain = wallet
            .bip321_uri(Some(Bip321UriOptions {
                ark: false,
                lightning: false,
                ..Default::default()
            }))
            .await
            .unwrap();
        assert!(only_onchain.ark_address.is_none() && only_onchain.onchain_address.is_some());
        let nothing = Bip321UriOptions {
            ark: false,
            ..Default::default()
        };
        assert!(recipient.bip321_uri(Some(nothing)).await.is_err());

        // BIP 321 with the attached onchain wallet and no amount: no invoice.
        let own = wallet.bip321_uri(None).await.unwrap();
        assert!(own.invoice.is_none() && own.ark_address.is_some());
        let onchain_address = own.onchain_address.unwrap();
        assert!(onchain.is_mine(onchain_address.clone()).await.unwrap());
        let parsed = wallet.parse_payment_request(own.uri).await.unwrap();
        assert!(parsed
            .options
            .iter()
            .any(|o| o.method.value == onchain_address));

        // A URI amount that disagrees with its invoice is a typed per-option error.
        let lnd = json(&["lncli", "addinvoice", "--amt=3000"]);
        let invoice = lnd["payment_request"].as_str().unwrap();
        let mismatch = wallet
            .parse_payment_request(format!("bitcoin:?amount=0.00004&lightning={invoice}"))
            .await
            .unwrap();
        assert_eq!(
            mismatch.options[0].errors,
            [PaymentMethodParsingError::AmountMismatch {
                expected_sats: 3_000,
                got_sats: 4_000
            }]
        );

        // Lightning through send_payment with send options.
        regtest(&["wait-lightning-sync"]);
        assert!(wallet.lightning_send_movement_id("invalid".into()).await.is_err());
        assert_eq!(wallet.lightning_send_movement_id("00".repeat(32)).await.unwrap(), None);
        let lnd = json(&["lncli", "addinvoice", "--amt=2000"]);
        let request = wallet
            .parse_payment_request(lnd["payment_request"].as_str().unwrap().into())
            .await
            .unwrap();
        assert_eq!(request.amount_sats, Some(2_000));
        let option = request.default_option.unwrap();
        assert!(option.method.method_type == "invoice" && !option.requires_amount);
        let options = LightningSendOptions {
            wait: true,
            retry_for_secs: Some(7),
        };
        let PaymentResult::Lightning { status } = wallet
            .send_payment(option.method, None, None, Some(options))
            .await
            .unwrap()
        else {
            panic!("expected a Lightning payment");
        };
        let LightningSendStatus::Paid { payment_hash, .. } = status else {
            panic!("expected settled Lightning payment, got {status:?}");
        };
        let movement_id = wallet.lightning_send_movement_id(payment_hash.clone()).await.unwrap().unwrap();
        let movement = wallet.history().await.unwrap().into_iter().find(|m| m.id == movement_id).unwrap();
        assert_eq!(movement.payment_hash, Some(payment_hash));
        assert_eq!(
            json(&["lncli", "lookupinvoice", lnd["r_hash"].as_str().unwrap()])["state"],
            "SETTLED"
        );

        // A retry time above the server maximum is capped, not refused.
        let lnd = json(&["lncli", "addinvoice", "--amt=1500"]);
        let status = wallet
            .pay_lightning_invoice(
                lnd["payment_request"].as_str().unwrap().into(),
                None,
                Some(LightningSendOptions {
                    wait: true,
                    retry_for_secs: Some(100_000),
                }),
            )
            .await
            .unwrap();
        assert!(paid(&status), "{status:?}");

        // Onchain through send_payment keeps the movement id.
        let destination = regtest(&["bcli", "getnewaddress"]);
        let request = wallet.parse_payment_request(destination).await.unwrap();
        let option = request.default_option.unwrap();
        assert_eq!(option.method.method_type, "bitcoin");
        let PaymentResult::Onchain { txid, movement_id } = wallet
            .send_payment(option.method, Some(20_000), None, None)
            .await
            .unwrap()
        else {
            panic!("expected an onchain payment");
        };
        regtest(&["generate", "1"]);
        let tx = json(&["bcli", "getrawtransaction", &txid, "true"]);
        assert!(tx["confirmations"].as_u64().unwrap() > 0);
        let history = wallet.history().await.unwrap();
        assert!(history.iter().any(|m| m.id == movement_id));
    });
}

#[test]
fn live_next_unused_addresses() {
    if std::env::var("BARK_REGTEST").as_deref() != Ok("1") {
        return;
    }
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let directory = tempfile::tempdir().unwrap();
        let mnemonic = generate_mnemonic().unwrap();
        let datadir = directory.path().join("sender");
        let onchain = OnchainWallet::default(
            Network::Regtest,
            mnemonic.clone(),
            config(),
            datadir.to_str().unwrap().into(),
        )
        .await
        .unwrap();
        let sender = Wallet::open_with_onchain(
            Network::Regtest,
            mnemonic,
            config(),
            args(&datadir),
            &onchain,
        )
        .await
        .unwrap();

        // Onchain: stable until a sync sees a payment, even an unconfirmed one.
        let first = onchain.next_unused_address().await.unwrap();
        assert_eq!(first, onchain.next_unused_address().await.unwrap());
        regtest(&["bcli", "sendtoaddress", &first, "0.01"]);
        assert_eq!(first, onchain.next_unused_address().await.unwrap());
        onchain.sync().await.unwrap();
        let second = onchain.next_unused_address().await.unwrap();
        assert_ne!(first, second);
        assert_eq!(second, onchain.next_unused_address().await.unwrap());
        regtest(&["generate", "1"]);
        onchain.sync().await.unwrap();
        sender.board_amount(300_000).await.unwrap();
        regtest(&["generate", "6"]);
        board::sync_until_registered(&sender).await;

        // Ark: stable until a received payment is synced.
        let recipient = Wallet::open(
            Network::Regtest,
            generate_mnemonic().unwrap(),
            config(),
            args(&directory.path().join("recipient")),
        )
        .await
        .unwrap();
        let ark = recipient.next_unused_address().await.unwrap();
        let again = recipient.next_unused_address().await.unwrap();
        assert_eq!((&ark.address, ark.index), (&again.address, again.index));
        assert_eq!(
            recipient.peek_address(ark.index).await.unwrap(),
            ark.address
        );
        sender
            .send_arkoor_payment(ark.address.clone(), 10_000)
            .await
            .unwrap();
        recipient.sync().await.unwrap();
        let next = recipient.next_unused_address().await.unwrap();
        assert_ne!(next.address, ark.address);
        assert!(next.index > ark.index);
        let again = recipient.next_unused_address().await.unwrap();
        assert_eq!((&next.address, next.index), (&again.address, again.index));
        // new_address still always derives.
        assert_ne!(recipient.new_address().await.unwrap(), next.address);
    });
}

async fn adopt(wallet: &Wallet, id: &str) -> Result<Option<ServerStatusAdoption>, BarkError> {
    wallet.trust_and_adopt_server_vtxo_status(id.into()).await
}

async fn state(wallet: &Wallet, id: &str) -> VtxoState {
    wallet.get_vtxo_by_id(id.into()).await.unwrap().state
}

#[test]
fn live_trust_and_adopt_server_vtxo_status() {
    if std::env::var("BARK_REGTEST").as_deref() != Ok("1") {
        return;
    }
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let directory = tempfile::tempdir().unwrap();
        let mnemonic = generate_mnemonic().unwrap();
        let datadir = directory.path().join("sender");
        let onchain = OnchainWallet::default(
            Network::Regtest,
            mnemonic.clone(),
            config(),
            datadir.to_str().unwrap().into(),
        )
        .await
        .unwrap();
        let sender = Wallet::open_with_onchain(
            Network::Regtest,
            mnemonic,
            config(),
            args(&datadir),
            &onchain,
        )
        .await
        .unwrap();
        regtest(&["send-to", &onchain.new_address().await.unwrap(), "0.01"]);
        onchain.sync().await.unwrap();
        sender.board_amount(300_000).await.unwrap();
        regtest(&["generate", "6"]);
        board::sync_until_registered(&sender).await;

        let seed = generate_mnemonic().unwrap();
        let recipient = Wallet::open(
            Network::Regtest,
            seed.clone(),
            config(),
            args(&directory.path().join("recipient")),
        )
        .await
        .unwrap();
        let address = recipient.new_address().await.unwrap();
        sender.send_arkoor_payment(address, 20_000).await.unwrap();
        recipient.sync().await.unwrap();
        let [received] = &recipient.spendable_vtxos().await.unwrap()[..] else {
            panic!("expected one received VTXO");
        };
        let id = received.id.clone();
        assert_eq!(
            adopt(&recipient, &id).await.unwrap(),
            Some(ServerStatusAdoption::Spendable)
        );
        assert_eq!(state(&recipient, &id).await, VtxoState::Spendable);

        // Back up, then spend the VTXO after the backup.
        let restored_dir = directory.path().join("restored");
        std::fs::create_dir(&restored_dir).unwrap();
        recipient
            .create_snapshot(restored_dir.join("db.sqlite").to_str().unwrap().into())
            .await
            .unwrap();
        let address = sender.new_address().await.unwrap();
        recipient.send_arkoor_payment(address, 5_000).await.unwrap();
        assert_eq!(state(&recipient, &id).await, VtxoState::Spent);
        // Spent here and on the server: stays spent.
        assert_eq!(
            adopt(&recipient, &id).await.unwrap(),
            Some(ServerStatusAdoption::Spent)
        );
        assert_eq!(state(&recipient, &id).await, VtxoState::Spent);
        drop(recipient);

        // The restored backup still has it spendable, and sync doesn't ask the server.
        let restored = Wallet::open(Network::Regtest, seed, config(), args(&restored_dir))
            .await
            .unwrap();
        restored.sync().await.unwrap();
        assert_eq!(state(&restored, &id).await, VtxoState::Spendable);
        let before = restored.balance().await.unwrap().spendable_sats;
        assert_eq!(
            adopt(&restored, &id).await.unwrap(),
            Some(ServerStatusAdoption::Spent)
        );
        assert_eq!(state(&restored, &id).await, VtxoState::Spent);
        let after = restored.balance().await.unwrap().spendable_sats;
        assert_eq!(before - after, 20_000);

        // A locked VTXO is left alone: None, still locked.
        let own = sender.spendable_vtxos().await.unwrap()[0].id.clone();
        sender.lock_vtxos(vec![own.clone()], None).await.unwrap();
        assert_eq!(adopt(&sender, &own).await.unwrap(), None);
        assert!(matches!(
            state(&sender, &own).await,
            VtxoState::Locked { .. }
        ));
        sender.unlock_vtxos(vec![own.clone()], None).await.unwrap();

        // Another wallet's VTXO and an invalid id are errors.
        assert!(adopt(&restored, &own).await.is_err());
        assert!(adopt(&restored, "not a vtxo").await.is_err());
    });
}

#[test]
fn live_delegated_refresh_round_state_exposes_input_vtxo_ids() {
    if std::env::var("BARK_REGTEST").as_deref() != Ok("1") {
        return;
    }
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let directory = tempfile::tempdir().unwrap();
        let mnemonic = generate_mnemonic().unwrap();
        let datadir = directory.path().join("wallet");
        let onchain = OnchainWallet::default(
            Network::Regtest,
            mnemonic.clone(),
            config(),
            datadir.to_str().unwrap().into(),
        )
        .await
        .unwrap();
        let mut settings = config();
        settings.auto_refresh_strategy = Some(bark_bolt_ffi::AutoRefreshStrategy::Delegated);
        // Mine six confirmations, leaving one block before the 36-block threshold.
        settings.board_lifetime = Some(43);
        let wallet = Wallet::open_with_onchain(
            Network::Regtest,
            mnemonic,
            settings,
            args(&datadir),
            &onchain,
        )
        .await
        .unwrap();
        regtest(&["send-to", &onchain.new_address().await.unwrap(), "0.01"]);
        onchain.sync().await.unwrap();
        wallet.board_amount(100_000).await.unwrap();
        regtest(&["generate", "6"]);
        board::sync_until_registered(&wallet).await;

        let [vtxo] = &wallet.spendable_vtxos().await.unwrap()[..] else {
            panic!("expected one boarded VTXO");
        };
        let vtxo_id = vtxo.id.clone();
        // A later request must preserve Bark's automatic, earlier schedule.
        let scheduled_height = vtxo.expiry_height - 24;
        let automatic = wallet.pending_round_states().await.unwrap();
        assert_eq!(automatic.len(), 1);
        assert_eq!(automatic[0].scheduled_height, Some(scheduled_height));

        let ids = vec![vtxo_id.clone()];
        assert_eq!(
            wallet.interactive_refresh_set(ids.clone()).await.unwrap(),
            ids
        );
        assert_eq!(
            wallet
                .vtxos_within_participation_limits(ids.clone())
                .await
                .unwrap(),
            ids
        );
        let delegated = wallet
            .request_delegated_refresh(ids.clone(), Some(vtxo.expiry_height - 10))
            .await
            .unwrap();
        assert_eq!(delegated.len(), 1);
        assert_eq!(delegated[0].id, automatic[0].id);
        assert_eq!(delegated[0].input_vtxo_ids, ids);
        assert_eq!(delegated[0].scheduled_height, Some(scheduled_height));
        assert!(wallet
            .flush_refresh_schedule()
            .await
            .unwrap()
            .failed
            .is_empty());
        assert!(wallet
            .flush_refresh_schedule_if_due()
            .await
            .unwrap()
            .is_none());

        let round = wallet
            .refresh_vtxos_scheduled(vec![vtxo_id.clone()], vtxo.expiry_height - 10)
            .await
            .unwrap()
            .expect("scheduled delegated refresh should return a RoundState");
        assert_eq!(round.id, automatic[0].id);
        assert!(!round.ongoing);
        assert_eq!(round.state, RoundFlowKind::DelegatedPending);
        assert_eq!(round.scheduled_height, Some(scheduled_height));
        assert_eq!(round.input_vtxo_ids, vec![vtxo_id.clone()]);

        let pending = wallet.pending_round_states().await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, round.id);
        assert_eq!(pending[0].state, RoundFlowKind::DelegatedPending);
        assert_eq!(pending[0].scheduled_height, Some(scheduled_height));
        assert_eq!(pending[0].input_vtxo_ids, vec![vtxo_id.clone()]);

        // A DelegatedPending participation leaves its input
        // VTXO Spendable (not locked), so pending_round_input_vtxos() omits it.
        assert_eq!(state(&wallet, &vtxo_id).await, VtxoState::Spendable);
        assert!(wallet.pending_round_input_vtxos().await.unwrap().is_empty());

        assert_eq!(wallet.maintenance_refresh().await.unwrap(), None);
        regtest(&["generate", "1"]);
        wallet.sync().await.unwrap();
        let Some(bark_bolt_ffi::MaintenanceRefresh::Delegated { round_state_id }) =
            wallet.maintenance_refresh().await.unwrap()
        else {
            panic!("expected delegated refresh at the inclusive threshold");
        };
        let rounds = wallet.pending_round_states().await.unwrap();
        let submitted = rounds
            .iter()
            .find(|state| state.id == round_state_id)
            .unwrap();
        assert_eq!(submitted.scheduled_height, None);
        assert_eq!(submitted.input_vtxo_ids, vec![vtxo_id]);
    });
}

#[test]
fn live_htlc_claim_and_expired_refund() {
    if std::env::var("BARK_REGTEST").as_deref() != Ok("1") {
        return;
    }
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let directory = tempfile::tempdir().unwrap();
        let mnemonic = generate_mnemonic().unwrap();
        let datadir = directory.path().join("sender");
        let onchain = OnchainWallet::default(
            Network::Regtest,
            mnemonic.clone(),
            config(),
            datadir.to_str().unwrap().into(),
        )
        .await
        .unwrap();
        let wallet = Wallet::open_with_onchain(
            Network::Regtest,
            mnemonic.clone(),
            config(),
            args(&datadir),
            &onchain,
        )
        .await
        .unwrap();
        let recipient = Wallet::open(
            Network::Regtest,
            generate_mnemonic().unwrap(),
            config(),
            args(&directory.path().join("recipient")),
        )
        .await
        .unwrap();
        regtest(&["send-to", &onchain.new_address().await.unwrap(), "0.01"]);
        onchain.sync().await.unwrap();
        use bark_bolt_ffi::{
            decode_vtxo, generate_preimage, payment_hash_for_preimage, HtlcSendPhase,
            OnchainSendAmount,
        };
        let tip = onchain.tip_height().await.unwrap();
        wallet
            .board_with_expiry(
                OnchainSendAmount::Amount {
                    amount_sats: 100_000,
                },
                tip + 280,
            )
            .await
            .unwrap();
        regtest(&["generate", "6"]);
        board::sync_until_registered(&wallet).await;
        wallet.board_amount(100_000).await.unwrap();
        regtest(&["generate", "6"]);
        board::sync_until_registered(&wallet).await;
        let eligible = wallet.entire_wallet_exit_vtxos().await.unwrap();
        assert_eq!(eligible.len(), 2);
        assert!(eligible.iter().any(|v| v.expiry_height == tip + 280));
        let start = wallet.balance_summary().await.unwrap().spendable_sats;
        let claim_key = recipient
            .derive_store_next_keypair()
            .await
            .unwrap()
            .public_key;
        let preimage = generate_preimage();
        let hash = payment_hash_for_preimage(preimage.clone()).unwrap();
        let amount = 130_000;
        let expiry = tip + 100;
        let package = wallet
            .create_htlc(amount, claim_key.clone(), hash.clone(), expiry)
            .await
            .unwrap();
        assert_eq!(package.len(), 2);
        let mut ids = Vec::new();
        for encoded in &package {
            let output = decode_vtxo(encoded.clone()).unwrap();
            assert!(output.user_pubkey.is_none());
            let policy = output.htlc_policy.unwrap();
            assert_eq!(policy.claim_pubkey, claim_key);
            assert_eq!(policy.payment_hash, hash);
            assert_eq!(policy.expiry_height, expiry);
            ids.push(output.id);
        }
        drop(wallet);
        let wallet = Wallet::open_with_onchain(
            Network::Regtest,
            mnemonic,
            config(),
            args(&datadir),
            &onchain,
        )
        .await
        .unwrap();
        let pending = wallet.pending_htlc_sends().await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].phase, HtlcSendPhase::AwaitingSettlement);
        assert_eq!(pending[0].policy.payment_hash, hash);
        assert_eq!(pending[0].htlc_vtxo_ids, ids);
        for id in &ids {
            assert!(package.contains(&wallet.vtxo_encoded(id.clone()).await.unwrap()));
        }
        let error = wallet.unlock_vtxos(ids.clone(), None).await.unwrap_err();
        for id in &ids {
            assert!(error.message.contains(id), "{}", error.message);
        }
        let stored = wallet.htlc_vtxos().await.unwrap();
        assert_eq!(stored.len(), 2);
        assert!(stored
            .iter()
            .all(|v| matches!(v.state, VtxoState::Locked { holder: None })));
        assert!(wallet.htlc_preimage(hash.clone()).await.unwrap().is_none());
        assert!(recipient
            .claim_htlc(package[..1].to_vec(), preimage.clone(), amount)
            .await
            .is_err());
        assert!(recipient
            .claim_htlc(vec![package[0].clone(); 2], preimage.clone(), amount)
            .await
            .unwrap_err()
            .message
            .contains("duplicate"));
        assert!(recipient
            .claim_htlc(package.clone(), generate_preimage(), amount)
            .await
            .is_err());
        assert!(recipient
            .htlc_preimage(hash.clone())
            .await
            .unwrap()
            .is_none());
        let received = recipient
            .claim_htlc(package, preimage.clone(), amount)
            .await
            .unwrap();
        let encoded = recipient
            .vtxo_encoded(received[0].id.clone())
            .await
            .unwrap();
        assert!(bark_bolt_ffi::has_script_arkoor_genesis(encoded).unwrap());
        assert_eq!(received.iter().map(|v| v.amount_sats).sum::<u64>(), amount);
        assert_eq!(
            recipient.balance_summary().await.unwrap().spendable_sats,
            amount
        );
        assert!(recipient.pending_htlc_receives().await.unwrap().is_empty());
        wallet.sync_pending_htlcs().await.unwrap();
        assert_eq!(
            wallet.htlc_preimage(hash.clone()).await.unwrap(),
            Some(preimage)
        );
        assert!(wallet.pending_htlc_sends().await.unwrap().is_empty());
        assert!(wallet.htlc_vtxos().await.unwrap().is_empty());
        let history = wallet.history().await.unwrap();
        let movement = history
            .iter()
            .find(|m| Some(m.id) == pending[0].movement_id)
            .unwrap();
        assert_eq!(movement.payment_hash.as_deref(), Some(hash.as_str()));
        assert_eq!(movement.effective_balance_sats, -(amount as i64));
        let left = start - amount;
        assert_eq!(wallet.balance_summary().await.unwrap().spendable_sats, left);

        let refund_hash = payment_hash_for_preimage(generate_preimage()).unwrap();
        let expiry = onchain.tip_height().await.unwrap() + 24;
        wallet
            .create_htlc(15_000, claim_key, refund_hash.clone(), expiry)
            .await
            .unwrap();
        regtest(&["generate", "25"]);
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                wallet.sync_pending_htlcs().await.unwrap();
                if wallet.pending_htlc_sends().await.unwrap().is_empty() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
        })
        .await
        .expect("expired contract not refunded");
        assert!(wallet.htlc_preimage(refund_hash).await.unwrap().is_none());
        assert!(wallet.htlc_vtxos().await.unwrap().is_empty());
        assert_eq!(wallet.balance_summary().await.unwrap().spendable_sats, left);
    });
}

#[test]
fn live_standalone_refresh_manager_and_round_handoff() {
    if std::env::var("BARK_REGTEST").as_deref() != Ok("1") {
        return;
    }
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let directory = tempfile::tempdir().unwrap();
        let mnemonic = generate_mnemonic().unwrap();
        let datadir = directory.path().join("sender");
        let onchain = OnchainWallet::default(
            Network::Regtest,
            mnemonic.clone(),
            config(),
            datadir.to_str().unwrap().into(),
        )
        .await
        .unwrap();
        let mut settings = config();
        settings.daemon_sync_interval_secs = Some(1);
        let wallet = Wallet::open_with_onchain(
            Network::Regtest,
            mnemonic,
            settings,
            args(&datadir),
            &onchain,
        )
        .await
        .unwrap();
        use std::time::Duration;
        use tokio::time::timeout;
        let wait = Duration::from_secs(20);
        let observer = wallet.refresh_manager();
        let tip = wallet.tip_height().await.unwrap();
        assert!(wallet.refresh_flush_due(tip));
        assert_eq!(wallet.vtxo_refresh_schedule_freeze(), 2);
        wallet.run_refresh_manager().await.unwrap();
        wallet.run_refresh_manager().await.unwrap();
        let initial = timeout(wait, observer.next_report())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(!initial.rounds_disabled);
        assert!(initial.failed.is_empty());
        assert!(!wallet.refresh_flush_due(tip));
        assert!(wallet.latest_refresh_report().is_some());
        regtest(&["generate", "1"]);
        timeout(wait, observer.next_report())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(!wallet.refresh_flush_due(tip + 1));
        let before = wallet.refresh_generation();
        regtest(&["send-to", &onchain.new_address().await.unwrap(), "0.01"]);
        onchain.sync().await.unwrap();
        let board = wallet.board_amount(100_000).await.unwrap();
        regtest(&["generate", "6"]);
        board::sync_until_registered(&wallet).await;
        let generation = timeout(wait, observer.next_change())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(generation > before);
        let report = wallet.shutdown_refresh_manager().await.unwrap();
        assert!(report.failed.is_empty());
        observer.stop();
        assert!(observer.next_report().await.unwrap().is_none());
        assert!(observer.next_change().await.unwrap().is_none());

        let round = wallet
            .join_next_round_refresh(board.vtxo_ids.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(round.input_vtxo_ids, board.vtxo_ids);
        assert!(round.ongoing);
        assert!(wallet
            .pending_round_states()
            .await
            .unwrap()
            .iter()
            .any(|s| s.id == round.id));
        wallet.cancel_pending_round(round.id).await.unwrap();

        wallet.run_refresh_manager().await.unwrap();
        timeout(wait, wallet.run_daemon()).await.unwrap().unwrap();
        wallet.run_refresh_manager().await.unwrap();
        timeout(wait, wallet.stop_daemon_wait())
            .await
            .unwrap()
            .unwrap();
        let observer = wallet.refresh_manager();
        wallet.run_refresh_manager().await.unwrap();
        drop(wallet);
        timeout(wait, async {
            while observer.next_report().await.unwrap().is_some() {}
        })
        .await
        .expect("a stopped observer must not retain the wallet");
    });
}

#[test]
fn live_manual_sync_daemon_allows_standalone_refresh_in_either_order() {
    if std::env::var("BARK_REGTEST").as_deref() != Ok("1") {
        return;
    }
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        use std::time::Duration;
        use tokio::time::timeout;

        for daemon_first in [true, false] {
            let directory = tempfile::tempdir().unwrap();
            let mut settings = config();
            settings.daemon_manual_sync = Some(true);
            settings.daemon_sync_interval_secs = Some(1);
            let mut open = args(directory.path());
            open.run_daemon = daemon_first;
            let wallet = Wallet::open(
                Network::Regtest,
                generate_mnemonic().unwrap(),
                settings,
                open,
            )
            .await
            .unwrap();
            let tip = wallet.tip_height().await.unwrap();
            let observer = wallet.refresh_manager();
            let wait = Duration::from_secs(15);
            wallet.run_refresh_manager().await.unwrap();
            timeout(wait, observer.next_report())
                .await
                .expect("initial refresh")
                .unwrap()
                .unwrap();
            assert!(!wallet.refresh_flush_due(tip));
            if !daemon_first {
                wallet.run_daemon().await.unwrap();
            }
            regtest(&["generate", "1"]);
            timeout(wait, observer.next_report())
                .await
                .expect("refresh after mining")
                .unwrap()
                .unwrap();
            assert!(!wallet.refresh_flush_due(tip + 1));
            wallet.shutdown_refresh_manager().await.unwrap();
            wallet.stop_daemon_wait().await.unwrap();
        }
    });
}
