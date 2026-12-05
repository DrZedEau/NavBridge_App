//! SRP-6a, the server's side, as pair-setup uses it: the 3072-bit group of
//! RFC 5054 (RFC 3526's prime, which OpenSSL carries) with generator 5, and
//! SHA-512. The iPhone proves it knows the setup code without sending it, and
//! both sides end with the same session key.

use openssl::bn::{BigNum, BigNumContext, BigNumRef};
use openssl::error::ErrorStack;

use super::crypto::sha512;

/// The group's size in bytes: values are padded to it.
pub const LENGTH: usize = 384;
pub const GENERATOR: u32 = 5;

pub struct SrpServer {
    username: String,
    salt: Vec<u8>,
    prime: BigNum,
    verifier: BigNum,
    private: BigNum,
    /// B, padded.
    public: Vec<u8>,
}

fn text(e: ErrorStack) -> String {
    e.to_string()
}

/// `n` in big-endian bytes, padded to the group's size.
pub fn pad(n: &BigNumRef) -> Result<Vec<u8>, String> {
    n.to_vec_padded(LENGTH as i32).map_err(text)
}

impl SrpServer {
    /// For `username` and `password`, with a random salt and private key.
    pub fn new(username: &str, password: &str) -> Result<Self, String> {
        let (mut salt, mut private) = ([0u8; 16], [0u8; 32]);
        openssl::rand::rand_bytes(&mut salt).map_err(text)?;
        openssl::rand::rand_bytes(&mut private).map_err(text)?;
        Self::with(username, password, &salt, &private)
    }

    /// With the salt and private key given.
    pub fn with(
        username: &str,
        password: &str,
        salt: &[u8],
        private: &[u8],
    ) -> Result<Self, String> {
        let mut context = BigNumContext::new().map_err(text)?;
        let prime = BigNum::get_rfc3526_prime_3072().map_err(text)?;
        let generator = BigNum::from_u32(GENERATOR).map_err(text)?;
        // x = H(salt | H(username ":" password)), v = g^x
        let inner = sha512(&[username.as_bytes(), b":", password.as_bytes()]);
        let x = BigNum::from_slice(&sha512(&[salt, &inner])).map_err(text)?;
        let mut verifier = BigNum::new().map_err(text)?;
        verifier
            .mod_exp(&generator, &x, &prime, &mut context)
            .map_err(text)?;
        // B = k v + g^b, with k = H(N | pad(g))
        let k = sha512(&[&prime.to_vec(), &pad(&generator)?]);
        let k = BigNum::from_slice(&k).map_err(text)?;
        let private = BigNum::from_slice(private).map_err(text)?;
        let (mut kv, mut gb, mut public) = (
            BigNum::new().map_err(text)?,
            BigNum::new().map_err(text)?,
            BigNum::new().map_err(text)?,
        );
        kv.mod_mul(&k, &verifier, &prime, &mut context)
            .map_err(text)?;
        gb.mod_exp(&generator, &private, &prime, &mut context)
            .map_err(text)?;
        public
            .mod_add(&kv, &gb, &prime, &mut context)
            .map_err(text)?;
        Ok(Self {
            username: username.into(),
            salt: salt.to_vec(),
            public: pad(&public)?,
            prime,
            verifier,
            private,
        })
    }

    pub fn salt(&self) -> &[u8] {
        &self.salt
    }

    /// B, padded, for the iPhone.
    pub fn public_key(&self) -> &[u8] {
        &self.public
    }

    /// Checks the iPhone's proof M1 for its public key A; returns the session
    /// key K and the server's proof M2. Implementations differ on whether g
    /// and S are padded where they are hashed, so each way is tried: only the
    /// right setup code matches any.
    pub fn verify(&self, client: &[u8], proof: &[u8]) -> Result<(Vec<u8>, [u8; 64]), String> {
        let mut context = BigNumContext::new().map_err(text)?;
        let a = BigNum::from_slice(client).map_err(text)?;
        let mut reduced = BigNum::new().map_err(text)?;
        reduced.nnmod(&a, &self.prime, &mut context).map_err(text)?;
        if reduced.num_bits() == 0 {
            return Err("the iPhone's public key is a multiple of the prime".into());
        }
        let padded_a = pad(&a)?;
        // u = H(pad(A) | pad(B)), S = (A v^u)^b
        let u = BigNum::from_slice(&sha512(&[&padded_a, &self.public])).map_err(text)?;
        let (mut vu, mut avu, mut s) = (
            BigNum::new().map_err(text)?,
            BigNum::new().map_err(text)?,
            BigNum::new().map_err(text)?,
        );
        vu.mod_exp(&self.verifier, &u, &self.prime, &mut context)
            .map_err(text)?;
        avu.mod_mul(&a, &vu, &self.prime, &mut context)
            .map_err(text)?;
        s.mod_exp(&avu, &self.private, &self.prime, &mut context)
            .map_err(text)?;
        let generator = BigNum::from_u32(GENERATOR).map_err(text)?;
        let hashed_prime = sha512(&[&self.prime.to_vec()]);
        let hashed_username = sha512(&[self.username.as_bytes()]);
        for g in [generator.to_vec(), pad(&generator)?] {
            let hashed_g = sha512(&[&g]);
            let mixed: Vec<u8> = hashed_prime
                .iter()
                .zip(hashed_g)
                .map(|(n, g)| n ^ g)
                .collect();
            for shared in [s.to_vec(), pad(&s)?] {
                let key = sha512(&[&shared]);
                // M1 = H(H(N) xor H(g) | H(I) | salt | A | B | K)
                let expected = sha512(&[
                    &mixed,
                    &hashed_username,
                    &self.salt,
                    &padded_a,
                    &self.public,
                    &key,
                ]);
                if expected[..] == *proof {
                    // M2 = H(A | M1 | K)
                    let answer = sha512(&[&padded_a, &expected, &key]);
                    return Ok((key.to_vec(), answer));
                }
            }
        }
        Err("the iPhone's proof does not match: not the setup code".into())
    }
}
