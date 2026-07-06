//! Aether-Swap AMM Pool Contract — Stellar / Soroban
//! Implements constant-product AMM (x * y = k)
//! Author: Alhaji-naira | Org: Aether-Swap

#![no_std]

use soroban_sdk::{
    contract, contractimpl, contracttype, symbol_short,
    token, Address, Env, Symbol,
};

// ─── Storage Keys ─────────────────────────────────────────────────────────────

#[contracttype]
#[derive(Clone)]
pub enum DataKey {
    TokenA,
    TokenB,
    ReserveA,
    ReserveB,
    TotalShares,
    Shares(Address),
    Admin,
    SwapFeeBps,
}

const TOPIC_ADD_LIQ: Symbol = symbol_short!("add_liq");
const TOPIC_REM_LIQ: Symbol = symbol_short!("rem_liq");
const TOPIC_SWAP: Symbol    = symbol_short!("swap");

// ─── Contract ─────────────────────────────────────────────────────────────────

#[contract]
pub struct AmmPoolContract;

#[contractimpl]
impl AmmPoolContract {
    /// Initialize pool. Called once by deployer.
    pub fn initialize(
        env: Env,
        admin: Address,
        token_a: Address,
        token_b: Address,
        swap_fee_bps: u32,
    ) {
        admin.require_auth();
        if env.storage().instance().has(&DataKey::TokenA) {
            panic!("already initialized");
        }
        assert!(swap_fee_bps <= 1_000, "fee cannot exceed 10%");
        env.storage().instance().set(&DataKey::Admin,        &admin);
        env.storage().instance().set(&DataKey::TokenA,      &token_a);
        env.storage().instance().set(&DataKey::TokenB,      &token_b);
        env.storage().instance().set(&DataKey::ReserveA,    &0_i128);
        env.storage().instance().set(&DataKey::ReserveB,    &0_i128);
        env.storage().instance().set(&DataKey::TotalShares, &0_i128);
        env.storage().instance().set(&DataKey::SwapFeeBps,  &swap_fee_bps);
    }

    /// Deposit token_a + token_b; mint LP shares. Returns shares minted.
    pub fn add_liquidity(
        env: Env,
        provider: Address,
        amount_a: i128,
        amount_b: i128,
        min_shares: i128,
    ) -> i128 {
        provider.require_auth();
        assert!(amount_a > 0 && amount_b > 0, "amounts must be positive");

        let reserve_a: i128    = env.storage().instance().get(&DataKey::ReserveA).unwrap();
        let reserve_b: i128    = env.storage().instance().get(&DataKey::ReserveB).unwrap();
        let total_shares: i128 = env.storage().instance().get(&DataKey::TotalShares).unwrap();
        let token_a: Address   = env.storage().instance().get(&DataKey::TokenA).unwrap();
        let token_b: Address   = env.storage().instance().get(&DataKey::TokenB).unwrap();

        let shares_to_mint = if total_shares == 0 {
            integer_sqrt(amount_a * amount_b)
        } else {
            let sa = amount_a * total_shares / reserve_a;
            let sb = amount_b * total_shares / reserve_b;
            sa.min(sb)
        };
        assert!(shares_to_mint >= min_shares, "slippage: insufficient shares");

        token::Client::new(&env, &token_a)
            .transfer(&provider, &env.current_contract_address(), &amount_a);
        token::Client::new(&env, &token_b)
            .transfer(&provider, &env.current_contract_address(), &amount_b);

        env.storage().instance().set(&DataKey::ReserveA, &(reserve_a + amount_a));
        env.storage().instance().set(&DataKey::ReserveB, &(reserve_b + amount_b));

        let prev: i128 = env.storage().persistent()
            .get(&DataKey::Shares(provider.clone())).unwrap_or(0);
        env.storage().persistent()
            .set(&DataKey::Shares(provider.clone()), &(prev + shares_to_mint));
        env.storage().instance()
            .set(&DataKey::TotalShares, &(total_shares + shares_to_mint));

        env.events().publish(
            (TOPIC_ADD_LIQ, provider),
            (amount_a, amount_b, shares_to_mint),
        );
        shares_to_mint
    }

    /// Burn LP shares; withdraw proportional reserves. Returns (amount_a, amount_b).
    pub fn remove_liquidity(
        env: Env,
        provider: Address,
        shares: i128,
        min_a: i128,
        min_b: i128,
    ) -> (i128, i128) {
        provider.require_auth();
        assert!(shares > 0, "shares must be positive");

        let provider_shares: i128 = env.storage().persistent()
            .get(&DataKey::Shares(provider.clone())).unwrap_or(0);
        assert!(provider_shares >= shares, "insufficient LP balance");

        let reserve_a: i128    = env.storage().instance().get(&DataKey::ReserveA).unwrap();
        let reserve_b: i128    = env.storage().instance().get(&DataKey::ReserveB).unwrap();
        let total_shares: i128 = env.storage().instance().get(&DataKey::TotalShares).unwrap();
        let token_a: Address   = env.storage().instance().get(&DataKey::TokenA).unwrap();
        let token_b: Address   = env.storage().instance().get(&DataKey::TokenB).unwrap();

        let amount_a = shares * reserve_a / total_shares;
        let amount_b = shares * reserve_b / total_shares;
        assert!(amount_a >= min_a, "slippage: token_a below min");
        assert!(amount_b >= min_b, "slippage: token_b below min");

        env.storage().persistent()
            .set(&DataKey::Shares(provider.clone()), &(provider_shares - shares));
        env.storage().instance()
            .set(&DataKey::TotalShares, &(total_shares - shares));
        env.storage().instance().set(&DataKey::ReserveA, &(reserve_a - amount_a));
        env.storage().instance().set(&DataKey::ReserveB, &(reserve_b - amount_b));

        token::Client::new(&env, &token_a)
            .transfer(&env.current_contract_address(), &provider, &amount_a);
        token::Client::new(&env, &token_b)
            .transfer(&env.current_contract_address(), &provider, &amount_b);

        env.events().publish(
            (TOPIC_REM_LIQ, provider),
            (shares, amount_a, amount_b),
        );
        (amount_a, amount_b)
    }

    /// Swap exact amount_in of token_in for >= min_amount_out of the other token.
    pub fn swap_exact_tokens_for_tokens(
        env: Env,
        trader: Address,
        token_in: Address,
        amount_in: i128,
        min_amount_out: i128,
    ) -> i128 {
        trader.require_auth();
        assert!(amount_in > 0, "amount_in must be positive");

        let token_a: Address = env.storage().instance().get(&DataKey::TokenA).unwrap();
        let token_b: Address = env.storage().instance().get(&DataKey::TokenB).unwrap();
        let fee_bps: u32     = env.storage().instance().get(&DataKey::SwapFeeBps).unwrap();
        let reserve_a: i128  = env.storage().instance().get(&DataKey::ReserveA).unwrap();
        let reserve_b: i128  = env.storage().instance().get(&DataKey::ReserveB).unwrap();

        assert!(reserve_a > 0 && reserve_b > 0, "pool has no liquidity");

        let is_a_in = token_in == token_a;
        assert!(is_a_in || token_in == token_b, "token_in not in pool");

        let (reserve_in, reserve_out, token_out) = if is_a_in {
            (reserve_a, reserve_b, token_b.clone())
        } else {
            (reserve_b, reserve_a, token_a.clone())
        };

        // Constant-product with fee: amount_out = (in_fee * Rout) / (Rin * 10000 + in_fee)
        let fee_factor       = 10_000_i128 - fee_bps as i128;
        let amount_in_fee    = amount_in * fee_factor;
        let amount_out       = (amount_in_fee * reserve_out) / (reserve_in * 10_000 + amount_in_fee);

        assert!(amount_out >= min_amount_out, "slippage: below min_amount_out");
        assert!(amount_out < reserve_out,     "insufficient pool liquidity");

        token::Client::new(&env, &token_in)
            .transfer(&trader, &env.current_contract_address(), &amount_in);
        token::Client::new(&env, &token_out)
            .transfer(&env.current_contract_address(), &trader, &amount_out);

        if is_a_in {
            env.storage().instance().set(&DataKey::ReserveA, &(reserve_a + amount_in));
            env.storage().instance().set(&DataKey::ReserveB, &(reserve_b - amount_out));
        } else {
            env.storage().instance().set(&DataKey::ReserveA, &(reserve_a - amount_out));
            env.storage().instance().set(&DataKey::ReserveB, &(reserve_b + amount_in));
        }

        env.events().publish(
            (TOPIC_SWAP, trader),
            (token_in, amount_in, token_out, amount_out),
        );
        amount_out
    }

    // ── Getters ──────────────────────────────────────────────────────────────

    pub fn get_reserves(env: Env) -> (i128, i128) {
        (
            env.storage().instance().get(&DataKey::ReserveA).unwrap_or(0),
            env.storage().instance().get(&DataKey::ReserveB).unwrap_or(0),
        )
    }

    pub fn get_shares(env: Env, provider: Address) -> i128 {
        env.storage().persistent().get(&DataKey::Shares(provider)).unwrap_or(0)
    }

    pub fn get_total_shares(env: Env) -> i128 {
        env.storage().instance().get(&DataKey::TotalShares).unwrap_or(0)
    }

    pub fn quote_swap(env: Env, token_in: Address, amount_in: i128) -> i128 {
        let token_a: Address = env.storage().instance().get(&DataKey::TokenA).unwrap();
        let fee_bps: u32     = env.storage().instance().get(&DataKey::SwapFeeBps).unwrap();
        let reserve_a: i128  = env.storage().instance().get(&DataKey::ReserveA).unwrap();
        let reserve_b: i128  = env.storage().instance().get(&DataKey::ReserveB).unwrap();
        if reserve_a == 0 || reserve_b == 0 { return 0; }
        let (ri, ro) = if token_in == token_a { (reserve_a, reserve_b) } else { (reserve_b, reserve_a) };
        let ff = 10_000_i128 - fee_bps as i128;
        let inf = amount_in * ff;
        (inf * ro) / (ri * 10_000 + inf)
    }
}

fn integer_sqrt(n: i128) -> i128 {
    if n <= 0 { return 0; }
    let mut x = n;
    let mut y = (x + 1) / 2;
    while y < x { x = y; y = (x + n / x) / 2; }
    x
}

// ─── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use soroban_sdk::{testutils::Address as _, Address, Env};

    fn setup_pool(env: &Env) -> (AmmPoolContractClient, Address, Address, Address, Address) {
        let admin    = Address::generate(env);
        let lp       = Address::generate(env);
        let token_a_id = env.register_stellar_asset_contract(admin.clone());
        let token_b_id = env.register_stellar_asset_contract(admin.clone());
        token::StellarAssetClient::new(env, &token_a_id).mint(&lp, &10_000_000);
        token::StellarAssetClient::new(env, &token_b_id).mint(&lp, &10_000_000);
        let pool_id = env.register_contract(None, AmmPoolContract);
        let pool = AmmPoolContractClient::new(env, &pool_id);
        pool.initialize(&admin, &token_a_id, &token_b_id, &30_u32);
        (pool, token_a_id, token_b_id, admin, lp)
    }

    #[test]
    fn test_full_flow() {
        let env = Env::default();
        env.mock_all_auths();
        let (pool, token_a, token_b, admin, lp) = setup_pool(&env);
        let trader = Address::generate(&env);
        token::StellarAssetClient::new(&env, &token_a).mint(&trader, &100_000);

        let shares = pool.add_liquidity(&lp, &1_000_000, &1_000_000, &1);
        assert!(shares > 0);

        let out = pool.swap_exact_tokens_for_tokens(&trader, &token_a, &10_000, &1);
        assert!(out > 0 && out < 10_000);

        let (ret_a, ret_b) = pool.remove_liquidity(&lp, &shares, &1, &1);
        assert!(ret_a > 0 && ret_b > 0);
    }
}
