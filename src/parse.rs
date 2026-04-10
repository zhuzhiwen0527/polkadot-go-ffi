//! Extrinsic → `GoTransaction`：Utility batch、Multisig、普通转账、质押（Staking）。

use crate::GoTransaction;
use serde_json::{json, Value as JsonValue};
use subxt::events::{Events, Phase};
use subxt::ext::scale_value::{Composite, Primitive, Value, ValueDef, Variant};
use subxt::PolkadotConfig;

// ---------------------------------------------------------------------------
// Value / scale-value helpers
// ---------------------------------------------------------------------------

pub(crate) fn field<'a, T>(c: &'a Composite<T>, key: &str) -> Option<&'a Value<T>> {
    match c {
        Composite::Named(named) => named.iter().find(|(k, _)| k == key).map(|(_, v)| v),
        _ => None,
    }
}

pub(crate) fn u128_field<T>(c: &Composite<T>, key: &str) -> Option<u128> {
    let v = field(c, key)?;
    match &v.value {
        ValueDef::Primitive(Primitive::U128(n)) => Some(*n),
        ValueDef::Primitive(Primitive::U256(a)) => {
            let mut out = 0u128;
            for i in 0..16.min(a.len()) {
                out |= (a[i] as u128) << (i * 8);
            }
            Some(out)
        }
        _ => None,
    }
}

fn extract_bytes<T: Clone>(v: &Value<T>, out: &mut Vec<u8>) {
    match &v.value {
        ValueDef::Primitive(Primitive::U128(n)) => out.push(*n as u8),
        ValueDef::Primitive(Primitive::U256(a)) => out.extend_from_slice(a),
        ValueDef::Composite(Composite::Unnamed(xs)) => {
            for x in xs {
                extract_bytes(x, out);
            }
        }
        ValueDef::Composite(Composite::Named(xs)) => {
            for (_, x) in xs {
                extract_bytes(x, out);
            }
        }
        ValueDef::Variant(Variant { values, .. }) => extract_bytes(
            &Value {
                value: ValueDef::Composite(values.clone()),
                context: v.context.clone(),
            },
            out,
        ),
        _ => {}
    }
}

pub(crate) fn account_ss58<T: Clone>(v: &Value<T>, url: &str) -> String {
    let mut raw = Vec::new();
    match &v.value {
        ValueDef::Variant(Variant { name, values }) if matches!(name.as_str(), "Id" | "Address32" | "Account") => {
            extract_bytes(
                &Value {
                    value: ValueDef::Composite(values.clone()),
                    context: v.context.clone(),
                },
                &mut raw,
            );
        }
        _ => extract_bytes(v, &mut raw),
    }
    if raw.len() < 32 {
        return String::new();
    }
    let mut id = [0u8; 32];
    if raw.len() == 33 && raw[0] == 0x00 {
        id.copy_from_slice(&raw[1..33]);
    } else {
        id.copy_from_slice(&raw[..32]);
    }
    let acc = sp_core::crypto::AccountId32::new(id);
    use sp_core::crypto::Ss58Codec;
    if let Some(prefix) = crate::SS58_PREFIXES.get(url) {
        acc.to_ss58check_with_version((*prefix).into())
    } else {
        acc.to_ss58check_with_version(42u16.into())
    }
}

/// `Box<RuntimeCall>` 等 newtype 常为单元素 unnamed composite。
fn peel_boxed<T: Clone>(v: &Value<T>) -> &Value<T> {
    match &v.value {
        ValueDef::Composite(Composite::Unnamed(xs)) if xs.len() == 1 => peel_boxed(&xs[0]),
        _ => v,
    }
}

// ---------------------------------------------------------------------------
// RuntimeCall 展开（batch / 内层嵌套枚举）
// ---------------------------------------------------------------------------

fn dispatch_nested_call(
    call: &Value<()>,
    base: &mut GoTransaction,
    events: &Events<PolkadotConfig>,
    url: &str,
    ext_idx: usize,
) -> Vec<GoTransaction> {
    let v = peel_boxed(call);
    let ValueDef::Variant(Variant { name, values }) = &v.value else {
        return Vec::new();
    };
    // `Balances`(`transfer_allow_death` { .. }) 双层 variant
    if let Composite::Unnamed(parts) = values {
        if parts.len() == 1 {
            if let ValueDef::Variant(inner) = &parts[0].value {
                return process_call(name, inner.name.as_str(), &inner.values, base, events, url, ext_idx);
            }
        }
    }
    process_call("Unknown_Pallet", name, values, base, events, url, ext_idx)
}

fn expand_utility_batch(
    pallet: &str,
    method: &str,
    fields: &Composite<()>,
    base: &mut GoTransaction,
    events: &Events<PolkadotConfig>,
    url: &str,
    ext_idx: usize,
) -> Option<Vec<GoTransaction>> {
    if pallet != "Utility" || !method.contains("batch") {
        return None;
    }
    let calls_val = field(fields, "calls")?;
    let ValueDef::Composite(Composite::Unnamed(calls)) = &calls_val.value else {
        return Some(Vec::new());
    };
    let mut out = Vec::new();
    for c in calls {
        out.extend(dispatch_nested_call(c, base, events, url, ext_idx));
    }
    Some(out)
}

fn expand_multisig(
    pallet: &str,
    method: &str,
    fields: &Composite<()>,
    base: &mut GoTransaction,
    events: &Events<PolkadotConfig>,
    url: &str,
    ext_idx: usize,
) -> Option<Vec<GoTransaction>> {
    if pallet != "Multisig" || !matches!(method, "as_multi" | "as_multi_threshold_1") {
        return None;
    }
    let phase = Phase::ApplyExtrinsic(ext_idx as u32);
    let multisig_from = events
        .iter()
        .filter_map(|e| e.ok())
        .find_map(|e| {
            if e.phase() != phase || e.pallet_name() != "Multisig" {
                return None;
            }
            match e.event_name() {
                "MultisigExecuted" | "NewMultisig" | "MultisigApproval" => {
                    let ev = e.decode_fields_unchecked_as::<Value<()>>().ok()?;
                    let ValueDef::Composite(comp) = ev.value else {
                        return None;
                    };
                    let who = field(&comp, "multisig")?;
                    let addr = account_ss58(who, url);
                    if addr.is_empty() {
                        None
                    } else {
                        Some(addr)
                    }
                }
                _ => None,
            }
        });
    if let Some(ms) = multisig_from {
        base.from = ms;
    }
    Some(match field(fields, "call") {
        Some(c) => dispatch_nested_call(c, base, events, url, ext_idx),
        None => Vec::new(),
    })
}

// ---------------------------------------------------------------------------
// 叶子调用：转账 vs 质押
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum LeafKind {
    Transfer { token: bool },
    Staking,
}

fn classify_leaf(pallet: &str, method: &str) -> Option<LeafKind> {
    const TRANSFER: &[&str] = &[
        "transfer",
        "transfer_keep_alive",
        "transfer_allow_death",
        "transfer_all",
    ];
    const STAKING: &[&str] = &[
        "nominate",
        "bond",
        "bond_extra",
        "unbond",
        "withdraw_unbonded",
        "set_payee",
        "payout_stakers",
    ];
    if TRANSFER.contains(&method) {
        Some(LeafKind::Transfer {
            token: pallet == "Assets",
        })
    } else if pallet == "Staking" && STAKING.contains(&method) {
        Some(LeafKind::Staking)
    } else {
        None
    }
}

fn tx_type_label(kind: LeafKind, pallet: &str, method: &str) -> String {
    match kind {
        LeafKind::Transfer { token } => {
            if token {
                "TokenTransfer".into()
            } else {
                "Transfer".into()
            }
        }
        LeafKind::Staking => format!("{pallet}.{method}"),
    }
}

fn fill_staking(
    method: &str,
    fields: &Composite<()>,
    base: &mut GoTransaction,
    events: &Events<PolkadotConfig>,
    url: &str,
    ext_idx: usize,
) -> JsonValue {
    let mut j = json!({ "skip": true });
    match method {
        "nominate" => {
            if let Some(v) = field(fields, "targets") {
                if let ValueDef::Composite(Composite::Unnamed(targets)) = &v.value {
                    let addrs: Vec<String> = targets
                        .iter()
                        .map(|t| account_ss58(t, url))
                        .filter(|s| !s.is_empty())
                        .collect();
                    j["targets"] = json!(addrs);
                }
            }
        }
        "withdraw_unbonded" => {
            let phase = Phase::ApplyExtrinsic(ext_idx as u32);
            let rows: Vec<JsonValue> = events
                .iter()
                .filter_map(|e| e.ok())
                .filter(|e| e.phase() == phase)
                .filter(|e| e.pallet_name() == "Staking" && e.event_name() == "Withdrawn")
                .filter_map(|e| {
                    let ev = e.decode_fields_unchecked_as::<Value<()>>().ok()?;
                    let ValueDef::Composite(comp) = ev.value else {
                        return None;
                    };
                    let mut row = json!({});
                    if let Some(a) = u128_field(&comp, "amount") {
                        row["amount"] = json!(a.to_string());
                    }
                    if let Some(sv) = field(&comp, "stash") {
                        let a = account_ss58(sv, url);
                        if !a.is_empty() {
                            row["stash"] = json!(a);
                        }
                    }
                    Some(row)
                })
                .collect();
            j["withdraw"] = if rows.is_empty() {
                JsonValue::Null
            } else {
                json!(rows)
            };
        }
        "bond" | "bond_extra" | "unbond" => {
            if let Some(v) = u128_field(fields, "value") {
                base.value = v.to_string();
                j["value"] = json!(v.to_string());
            }
        }
        _ => {}
    }
    j
}

fn fill_transfer(
    method: &str,
    fields: &Composite<()>,
    base: &mut GoTransaction,
    events: &Events<PolkadotConfig>,
    url: &str,
    pallet: &str,
    ext_idx: usize,
) {
    if pallet != "Balances" && pallet != "Assets" {
        return;
    }
    let mut parsed_value = u128_field(fields, "value");
    if parsed_value.is_none() && method == "transfer_all" {
        let phase = Phase::ApplyExtrinsic(ext_idx as u32);
        parsed_value = events
            .iter()
            .filter_map(|e| e.ok())
            .find_map(|e| {
                if e.phase() != phase || e.pallet_name() != "Balances" || e.event_name() != "Transfer" {
                    return None;
                }
                let ev = e.decode_fields_unchecked_as::<Value<()>>().ok()?;
                let ValueDef::Composite(comp) = ev.value else {
                    return None;
                };
                u128_field(&comp, "amount").or_else(|| u128_field(&comp, "value"))
            });
    }
    if let Some(v) = parsed_value {
        base.value = v.to_string();
    }
    if let Some(dest) = field(fields, "dest") {
        base.to = account_ss58(dest, url);
    }
}

fn parse_leaf(
    pallet: &str,
    method: &str,
    fields: &Composite<()>,
    base: &mut GoTransaction,
    events: &Events<PolkadotConfig>,
    url: &str,
    ext_idx: usize,
) -> Option<GoTransaction> {
    let kind = classify_leaf(pallet, method)?;
    base.tx_type = tx_type_label(kind, pallet, method);
    let extra = match kind {
        LeafKind::Staking => fill_staking(method, fields, base, events, url, ext_idx),
        LeafKind::Transfer { .. } => {
            fill_transfer(method, fields, base, events, url, pallet, ext_idx);
            json!({})
        }
    };
    if let Some(obj) = extra.as_object() {
        if !obj.is_empty() {
            base.input_data = extra.to_string();
        }
    }
    Some(base.clone())
}

// ---------------------------------------------------------------------------
// 入口
// ---------------------------------------------------------------------------

pub(crate) fn process_call(
    pallet: &str,
    method: &str,
    fields: &Composite<()>,
    base: &mut GoTransaction,
    events: &Events<PolkadotConfig>,
    url: &str,
    ext_idx: usize,
) -> Vec<GoTransaction> {
    if let Some(xs) = expand_utility_batch(pallet, method, fields, base, events, url, ext_idx) {
        return xs;
    }
    if let Some(xs) = expand_multisig(pallet, method, fields, base, events, url, ext_idx) {
        return xs;
    }
    parse_leaf(pallet, method, fields, base, events, url, ext_idx).into_iter().collect()
}