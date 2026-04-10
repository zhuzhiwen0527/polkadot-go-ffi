use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::sync::Arc;

use dashmap::DashMap;
use once_cell::sync::Lazy;
// 0.50 imports
use subxt::{OnlineClient, PolkadotConfig};
use subxt::config::RpcConfigFor;
use subxt::ext::scale_value::{Value, ValueDef};
use subxt::rpcs::RpcClient;
use subxt::rpcs::methods::legacy::LegacyRpcMethods;
use tokio::runtime::Runtime;
use serde::Serialize;
use chrono::{TimeZone, Utc};
use hex;
use sp_core_hashing::blake2_256;
use sp_core::crypto::{AccountId32, Ss58Codec};

mod parse;

static RUNTIME: Lazy<Runtime> = Lazy::new(|| Runtime::new().expect("Failed to create Tokio runtime"));
static CLIENTS: Lazy<DashMap<String, Arc<OnlineClient<PolkadotConfig>>>> = Lazy::new(DashMap::new);
static SS58_PREFIXES: Lazy<DashMap<String, u16>> = Lazy::new(DashMap::new);

fn ss58_prefix_by_url_fallback(url: &str) -> u16 {
    let u = url.to_ascii_lowercase();
    if u.contains("westend") {
        42
    } else if u.contains("kusama") {
        2
    } else if u.contains("polkadot") {
        0
    } else {
        42
    }
}

fn read_ss58_prefix_from_properties(props: &serde_json::Map<String, serde_json::Value>) -> Option<u16> {
    props
        .get("ss58Format")
        .and_then(|v| v.as_u64())
        .or_else(|| props.get("chainSS58").and_then(|v| v.as_u64()))
        .map(|v| v as u16)
}

async fn fetch_ss58_prefix(url: &str) -> u16 {
    let rpc_client = match RpcClient::from_url(url).await {
        Ok(c) => c,
        Err(_) => return ss58_prefix_by_url_fallback(url),
    };
    let methods = LegacyRpcMethods::<RpcConfigFor<PolkadotConfig>>::new(rpc_client);
    match methods.system_properties().await {
        Ok(props) => read_ss58_prefix_from_properties(&props)
            .unwrap_or_else(|| ss58_prefix_by_url_fallback(url)),
        Err(_) => ss58_prefix_by_url_fallback(url),
    }
}

#[derive(Serialize)]
struct GoBlock {
    chain_name: String,
    block_hash: String,
    block_number: i64,
    block_time: String,
    parent_hash: String,
    status: i32,
    transactions: Vec<GoTransaction>,
    transaction_ids: Vec<String>,
    size: i64,
    extra_data: String,
}

#[derive(Serialize, Clone)]
struct GoTransaction {
    chain_name: String,
    tx_hash: String,
    block_hash: String,
    block_number: i64,
    sender: String,
    from: String,
    to: String,
    value: String,
    fee: String,
    status: i32,
    input_data: String,
    #[serde(rename = "type")]
    tx_type: String,
    tx_index: i32,
}

async fn get_client(url: &str) -> Result<Arc<OnlineClient<PolkadotConfig>>, String> {
    let cached_client = {
        if let Some(client_ref) = CLIENTS.get(url) {
            Some(client_ref.value().clone())
        } else {
            None
        }
    }; 

    if let Some(client) = cached_client {
        if client.at_current_block().await.is_ok() {
            if !SS58_PREFIXES.contains_key(url) {
                let prefix = fetch_ss58_prefix(url).await;
                SS58_PREFIXES.insert(url.to_string(), prefix);
            }
            return Ok(client);
        }
        CLIENTS.remove(url);
    }

    let client = OnlineClient::<PolkadotConfig>::from_url(url)
        .await
        .map_err(|e| format!("Failed to connect: {}", e))?;

    let client_arc = Arc::new(client);
    CLIENTS.insert(url.to_string(), client_arc.clone());
    let prefix = fetch_ss58_prefix(url).await;
    SS58_PREFIXES.insert(url.to_string(), prefix);
    Ok(client_arc)
}

fn sender_ss58(address_bytes: Option<&[u8]>, url: &str) -> String {
    let Some(bytes) = address_bytes else {
        return String::new();
    };
    let mut b = [0u8; 32];
    if bytes.len() > 32 {
        b.copy_from_slice(&bytes[1..33]);
    } else if bytes.len() == 32 {
        b.copy_from_slice(&bytes[..32]);
    } else {
        return String::new();
    }
    let acc = AccountId32::new(b);
    if let Some(prefix) = SS58_PREFIXES.get(url) {
        acc.to_ss58check_with_version((*prefix).into())
    } else {
        acc.to_ss58check_with_version(42u16.into())
    }
}

#[no_mangle]pub extern "C" fn get_latest_block_number(url: *const c_char) -> i64 {
    if url.is_null() { return -1; }
    let url_str = unsafe { CStr::from_ptr(url) }.to_str().unwrap_or("");
    RUNTIME.block_on(async {
        let api = get_client(url_str).await.ok()?;
        let at_block = api.at_current_block().await.ok()?;
        Some(at_block.block_number() as i64)
    }).unwrap_or(-1)
}

#[no_mangle]pub extern "C" fn get_transactions_by_block(url: *const c_char, block_number: i64) -> *mut c_char {
    if url.is_null() { return std::ptr::null_mut(); }
    let url_str = unsafe { CStr::from_ptr(url) }.to_str().unwrap_or("");

    let json_res = RUNTIME.block_on(async {
        let api = get_client(url_str).await.ok()?;
        let at_block = api.at_block(block_number as u64).await.ok()?;

        let header = at_block.block_header().await.ok()?;
        let block_hash = at_block.block_hash();

        let events = at_block.events().fetch().await.ok()?; 
        let extrinsics = at_block.extrinsics().fetch().await.ok()?;

        let mut block_time_str = String::new();
        let mut final_tx_list = Vec::new();
        let mut tx_ids = Vec::new();

        for ext_res in extrinsics.iter() {
            if let Ok(ext) = ext_res {
                let pallet = ext.pallet_name().to_string();
                let method = ext.call_name().to_string();
                let tx_hash = format!("0x{}", hex::encode(blake2_256(ext.bytes())));
                let ext_idx = ext.index() as usize;

                let decoded = ext.decode_call_data_fields_unchecked_as::<Value>().ok();
                if decoded.is_none() { continue; }
                let ext_value = decoded.unwrap();

                if pallet == "Timestamp" && method == "set" {
                    if let ValueDef::Composite(comp) = &ext_value.value {
                        if let Some(ts) = parse::u128_field(comp, "now") {
                            block_time_str = Utc.timestamp_opt((ts/1000) as i64, ((ts % 1000) * 1_000_000) as u32).unwrap().to_rfc3339();
                        }
                    }
                    continue;
                }

                let mut status = 0;
                let mut fee = String::from("0");

                let phase_idx = subxt::events::Phase::ApplyExtrinsic(ext_idx as u32);
                let ext_events: Vec<_> = events.iter()
                    .filter_map(|e| e.ok())
                    .filter(|e| e.phase() == phase_idx)
                    .collect();

                for ev in &ext_events {
                    let ev_pallet = ev.pallet_name();
                    let ev_variant = ev.event_name();
                    if ev_pallet == "System" && ev_variant == "ExtrinsicSuccess" { status = 1; }
                    if ev_pallet == "TransactionPayment" && ev_variant == "TransactionFeePaid" {
                        if let Ok(ev_fields) = ev.decode_fields_unchecked_as::<Value>() {
                            if let ValueDef::Composite(comp) = ev_fields.value {
                                if let Some(fee_val) = parse::u128_field(&comp, "actual_fee") {
                                    fee = fee_val.to_string();
                                }
                            }
                        }
                    }
                }

                let sender = sender_ss58(ext.address_bytes(), url_str);
                let mut base_tx = GoTransaction {
                    chain_name: "Polkadot".into(),
                    tx_hash: tx_hash.clone(),
                    block_hash: format!("0x{}", hex::encode(block_hash)),
                    block_number,
                    sender: sender.clone(),
                    from: sender.clone(),
                    to: sender.clone(),
                    value: "0".into(),
                    fee,
                    status,
                    input_data: "{}".into(),
                    tx_type: "".into(),
                    tx_index: 0,
                };

                if let ValueDef::Composite(comp) = ext_value.value {
                    let mut parsed_txs = parse::process_call(&pallet, &method, &comp, &mut base_tx, &events, url_str, ext_idx);
                    for (idx, tx) in parsed_txs.iter_mut().enumerate() {
                        tx.tx_index = idx as i32;
                    }
                    if !parsed_txs.is_empty() {
                        tx_ids.push(tx_hash.clone());
                        final_tx_list.extend(parsed_txs);
                    }
                }
            }
        }

        let go_block = GoBlock {
            chain_name: "Polkadot".into(),
            block_hash: format!("0x{}", hex::encode(block_hash)),
            block_number,
            block_time: block_time_str,
            parent_hash: format!("0x{}", hex::encode(header.parent_hash)),
            status: 1,
            transactions: final_tx_list,
            transaction_ids: tx_ids,
            size: extrinsics.len() as i64,
            extra_data: format!("stateRoot:0x{}", hex::encode(header.state_root)),
        };

        Some(serde_json::to_string(&go_block).unwrap())
    }).unwrap_or_else(|| "{}".to_string());

    CString::new(json_res).unwrap().into_raw()
}

#[no_mangle]pub extern "C" fn free_string(s: *mut c_char) {
    if !s.is_null() { unsafe { let _ = CString::from_raw(s); } }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ffi_get_latest_block_number() {
        let url = CString::new("wss://rpc.polkadot.io:443").unwrap();
        let block_num = get_latest_block_number(url.as_ptr());
        println!("Latest Finalized Block: {}", block_num);
        assert!(block_num > 0);
    }

    #[test]
    fn test_ffi_get_transactions_by_block() {
        let url = CString::new("wss://rpc.polkadot.io:443").unwrap();
        let block_num = get_latest_block_number(url.as_ptr());

        println!("Fetching transactions for finalized block: {}", block_num);
        let json_ptr = get_transactions_by_block(url.as_ptr(), block_num);

        assert!(!json_ptr.is_null());

        let json_str = unsafe { CStr::from_ptr(json_ptr) }.to_str().unwrap();
        println!("\n=== Block JSON Result ===");
        if json_str.len() > 2000 {
            println!("{} ... [truncated]", &json_str[..2000]);
        } else {
            println!("{}", json_str);
        }
        println!("=========================\n");

        free_string(json_ptr);
    }

    #[test]
    fn test_hashxdc_block_12785418_batch() {
        let url = CString::new("wss://westend-asset-hub-rpc.polkadot.io").unwrap();
        let json_ptr = get_transactions_by_block(url.as_ptr(), 12785418);
        assert!(!json_ptr.is_null(), "FFI returned null");
        let json_str = unsafe { CStr::from_ptr(json_ptr) }.to_str().unwrap();
        assert_ne!(json_str, "{}", "RPC/block fetch failed (empty JSON)");
        let v: serde_json::Value = serde_json::from_str(json_str).expect("block JSON");
        let txs = v["transactions"].as_array().unwrap_or_else(|| {
            panic!("missing transactions array, got: {}", &json_str[..json_str.len().min(500)]);
        });
        println!("block 12785418 transaction count: {}", txs.len());
        assert!(!txs.is_empty(), "expected non-empty flattened txs for batch block");
        free_string(json_ptr);
    }

    #[test]
    fn test_hashxdc_block_12784475_multisig() {
        let url = CString::new("wss://westend-asset-hub-rpc.polkadot.io").unwrap();
        let json_ptr = get_transactions_by_block(url.as_ptr(), 12784475);
        assert!(!json_ptr.is_null(), "FFI returned null");
        let json_str = unsafe { CStr::from_ptr(json_ptr) }.to_str().unwrap();
        assert_ne!(json_str, "{}", "RPC/block fetch failed (empty JSON)");
        let v: serde_json::Value = serde_json::from_str(json_str).expect("block JSON");
        let txs = v["transactions"].as_array().unwrap_or_else(|| {
            panic!("missing transactions array, got: {}", &json_str[..json_str.len().min(500)]);
        });
        println!("block 12784475 transaction count: {}", txs.len());
        assert!(!txs.is_empty(), "expected non-empty txs for multisig block");
        free_string(json_ptr);
    }
}


#[no_mangle]pub extern "C" fn check_rpc_alive(url: *const c_char) -> i32 {
    if url.is_null() { return 0; }
    let url_str = unsafe { CStr::from_ptr(url) }.to_str().unwrap_or("");
    let is_alive = RUNTIME.block_on(async {
        if let Some(client_ref) = CLIENTS.get(url_str) {
            let client = client_ref.value().clone();
            drop(client_ref);
            if client.at_current_block().await.is_ok() {
                return 1;
            }
            CLIENTS.remove(url_str);
        }
        0
    });
    is_alive
}