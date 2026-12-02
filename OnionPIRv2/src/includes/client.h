#pragma once

#include "pir.h"
class PirClient {
public:
  PirClient(const PirParams &pirparms);
  PirClient(const PirParams &pirparms, const seal::SecretKey &secret_key);
  ~PirClient() = default;

  /**
  This is the core function for the client.
  High level steps:
  1. Compute the query indices.
  2. Creates a plain_query (pt in paper), add the first dimension, then encrypts it.
  3. For the rest dimensions, calculate required RGSW coefficients and insert
  them into the ciphertext. Result is $\tilde c$ in paper.
  @param entry_index The input to the PIR blackbox.
  @return returns a seal::Ciphertext with a a seed stored in
  c_1, which should not be touched before doing serialization.
  */
  seal::Ciphertext generate_query(const size_t entry_index);

  // similar to generate_query, but preparing query for fast_expand_qry.
  seal::Ciphertext fast_generate_query(const size_t entry_index);
  // Generate a fast query using an alternate logical parameter shape while
  // keeping this client's key/context unchanged.
  seal::Ciphertext fast_generate_query_with_params(const PirParams &query_params,
                                                   const size_t entry_index);
  // helper function for fast_generate_query
  void add_gsw_to_query(seal::Ciphertext &query, const std::vector<size_t> query_indices);

  // Build a single packed query for multiple subset parameter sets.
  // Each entry index is local to its corresponding subset.
  // Returns serialized query size in bytes via write_query_to_stream.
  seal::Ciphertext generate_packed_subset_query(
      const std::vector<PirParams> &subset_params,
      const std::vector<size_t> &subset_entry_indices,
      std::vector<size_t> &subset_offsets,
      std::vector<size_t> &subset_useful_counts,
      size_t &packed_expan_height);

  static size_t write_query_to_stream(const seal::Ciphertext &query, std::stringstream &data_stream);
  static size_t write_gsw_to_stream(const std::vector<Ciphertext> &gsw, std::stringstream &gsw_stream);
  size_t create_galois_keys(std::stringstream &galois_key_stream);
  // Same as create_galois_keys, but explicitly choose expansion height.
  size_t create_galois_keys_for_expan_height(size_t expan_height,
                                             std::stringstream &galois_key_stream);
  // decrypt the result returned from PIR. Assume modulus switching is applied.
  seal::Plaintext decrypt_reply(const seal::Ciphertext& reply);
  seal::Plaintext decrypt_ct(const seal::Ciphertext& ct);
  // Retrieves an entry from the plaintext containing the entry.
  std::vector<Ciphertext> generate_gsw_from_key();
  
  Entry get_entry_from_plaintext(const size_t entry_index, const seal::Plaintext plaintext) const;
  inline size_t get_client_id() const { return client_id_; }

  inline void test_budget(seal::Ciphertext &ct) {
    // calculate the noise budget of the ciphertext
    BENCH_PRINT("Noise budget: " << decryptor_.invariant_noise_budget(ct) << " bits");
  }

  // load the response from the stream and recover the ciphertext
  seal::Ciphertext load_resp_from_stream(std::stringstream &resp_stream);
  size_t save_secret_key_to_stream(std::stringstream &sk_stream) const;
  static seal::SecretKey load_secret_key_from_stream(const PirParams &pir_params,
                                                     std::stringstream &sk_stream);

  // given a ciphertext, decrypt it using the given small_q_, the
  // stored secret key, and the stored plaintext modulus.
  seal::Plaintext decrypt_mod_q(const seal::Ciphertext &ciphertext, const uint64_t small_q) const; 

  // given a ciphertext, decrypt it using the decryptor associated with small_q_ stored in PirParams
  seal::Plaintext decrypt_mod_q(const seal::Ciphertext &ciphertext) const; 


  friend class PirTest;

private:
  const size_t client_id_;
  PirParams pir_params_;
  seal::SEALContext context_;
  seal::KeyGenerator keygen_;
  seal::SecretKey secret_key_;
  seal::Decryptor decryptor_;
  seal::Encryptor encryptor_;
  seal::Evaluator evaluator_;
  std::unique_ptr<seal::Decryptor> decryptor_mod_q_prime_;
  seal::SEALContext context_mod_q_prime_;
  std::vector<size_t> dims_;
  
  // Gets the corresponding plaintext index in a database for a given entry index
  size_t get_database_plain_index(size_t entry_index);

  // Gets the query indices for a given plaintext
  std::vector<size_t> get_query_indices(size_t plaintext_index);

  // switching the secret key mod old_q to mod new_q
  // This matters since sk is a tenary polynomial, which contains -1 mod q.
  seal::SecretKey sk_mod_switch(const seal::SecretKey &sk, const seal::EncryptionParameters &new_params) const;
  
  seal::SEALContext init_mod_q_prime();

};






