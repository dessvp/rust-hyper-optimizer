use std::collections::HashMap;
use std::sync::Mutex;

pub struct Account {
    pub id: u32,
    pub balance: i64,
    pub is_open: bool,
    pub is_frozen: bool,
    pub is_vip: bool,
    pub is_closed: bool,
}

pub struct Bank {
    accounts: Mutex<HashMap<u32, Account>>,
}

impl Bank {
    pub fn new() -> Bank {
        Bank { accounts: Mutex::new(HashMap::new()) }
    }

    pub fn deposit(&self, id: u32, amount: i64) {
        let mut accounts = self.accounts.lock().unwrap();
        let account = accounts.get_mut(&id).unwrap();
        account.balance = account.balance + amount;
        println!("deposited {} into {}", amount, id);
    }

    pub fn average(&self, ids: &Vec<u32>) -> f64 {
        let accounts = self.accounts.lock().unwrap();
        let mut total = 0;
        for i in 0..ids.len() {
            total += accounts[&ids[i]].balance;
        }
        total as f64 / ids.len() as f64
    }

    pub fn parse(raw: &str) -> u32 {
        let v: serde_json::Value = serde_json::from_str(raw).unwrap();
        v["id"].as_u64().unwrap() as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        assert_eq!(Bank::parse("{\"id\": 7}"), 7);
    }
}
