#pragma once

#include "gsw_eval.h"
#include "pir.h"
#include <optional>

#define RAW_DB_FILE "./rawDB.bin"

// typedef std::vector<std::optional<seal::Plaintext>> DatabaseChunk;  // 256 plaintexts
typedef std::unique_ptr<std::optional<seal::Plaintext>[]> DatabaseChunk;  // Heap allocation for N_1 plaintexts
typedef std::unique_ptr<std::optional<seal::Plaintext>[]> Database;       // One consecutive huge vector for the entire database on heap

class PirServer {
public:
  // If manage_raw_db_file is true, the server will delete RAW_DB_FILE on
  // construction/destruction (used by the "full" server that generates data).
  // Subset servers should set this to false to avoid deleting the full server's
  // raw DB file.
  PirServer(const PirParams &pir_params, bool manage_raw_db_file = true,
            bool allocate_plain_db = true, bool allocate_aligned_db = true);
  ~PirServer();

  /**
   * Generate random data for the server database and directly set the database.
   * It pushes the data to the database in chunks.
   */
  void gen_data();

  // push one chunk of entry to the given database
  void push_database_chunk(std::vector<Entry> &chunk_entry, const size_t chunk_idx);

  // Given the client id and a packed client query, this function first unpacks the query, then returns the retrieved encrypted result.
  seal::Ciphertext make_query(const size_t client_id, std::stringstream &query_stream);

  // return the number of bits needed to represent the server reponse
  size_t save_resp_to_stream(const seal::Ciphertext &response, std::stringstream &resp_stream);

  /**
   * @brief A clever way to evaluate the external product for second to last dimensions. 
   * 
   * @param result The BFV ciphertexts
   * @param selection_cipher A single RGSW(b) ciphertext, where b \in {0, 1}. 0 to get the first half of the result, 1 to get the second half.
   */
  void other_dim_mux(std::vector<seal::Ciphertext> &result, GSWCiphertext &selection_cipher);
  
  void set_client_galois_key(const size_t client_id, std::stringstream &gsw_stream);
  void set_client_gsw_key(const size_t client_id, std::stringstream &gsw_stream);
  void initialize_empty_database();
  void set_entry(const size_t index, const Entry &entry);
  void clear_entry(const size_t index);
  void clear_all_entries();
  inline size_t catalog_size() const { return pir_params_.get_num_entries(); }
  inline size_t item_size() const { return pir_params_.get_entry_size(); }

  /**
  Asking the server to return the entry at the given (abstract) index.
  This is not doing PIR. So this reveals the index to the server. This is
  only for testing purposes.
  */
  Entry direct_get_entry(const size_t index) const;

  /**
   * @brief Create a new PirServer instance whose database consists only of the
   * entries at the given indices of this server's database.
   *
   * This reuses the underlying SEAL parameters from the current PirParams so
   * that keys can be shared, but recomputes a smaller logical database shape
   * sized to `subset_indices.size()`. The data is copied from the already
   * NTT-transformed and realigned `db_aligned_`, so the subset server can
   * immediately answer PIR queries on the smaller database.
   *
   * Precondition: we currently assume one entry per plaintext
   * (`get_num_entries_per_plaintext() == 1`), which is satisfied when
   * `DatabaseConstants::EntrySize == 0` under the intended invariant.
   */
  std::unique_ptr<PirServer>
  create_subset_server(const std::vector<size_t> &subset_indices) const;

  // Run PIR starting from an already-expanded useful query vector.
  // query_vector layout:
  // [first_dim entries][l * (dims.size()-1) entries for GSW reconstruction].
  seal::Ciphertext make_query_from_expanded(
      const size_t client_id, std::vector<seal::Ciphertext> query_vector);

  // Process one packed query for multiple subset servers by expanding once,
  // slicing by subset_offsets/subset_useful_counts, and running each subset
  // server independently.
  std::vector<seal::Ciphertext> make_packed_subset_queries(
      const size_t client_id, std::stringstream &packed_query_stream,
      const std::vector<PirServer *> &subset_servers,
      const std::vector<size_t> &subset_offsets,
      const std::vector<size_t> &subset_useful_counts,
      const size_t packed_expan_height) const;

  friend class PirTest;

private:
  bool manage_raw_db_file_ = true;
  size_t num_pt_;
  seal::SEALContext context_;
  seal::Evaluator evaluator_;
  std::vector<size_t> dims_;
  std::map<size_t, seal::GaloisKeys> client_galois_keys_;
  std::map<size_t, GSWCiphertext> client_gsw_keys_;
  // May be left unallocated for subset servers that only need db_aligned_.
  Database db_; // pointer to the entire database vector
  std::unique_ptr<uint64_t[]> db_aligned_; // aligned database for fast first dim
  const uint64_t *db_source_aligned_ = nullptr; // source for subset-view servers
  size_t db_source_num_pt_ = 0; // plaintext count stride of db_source_aligned_
  std::vector<size_t> source_pt_indices_; // local pt -> source pt (SIZE_MAX => padded zero)
  size_t source_useful_entries_ = 0; // number of valid local plaintext entries
  bool has_invalid_source_indices_ = false; // true if mapping contains SIZE_MAX within useful range
  std::vector<uint128_t> inter_res_; // pointer to the intermediate result vector for fst dim
  PirParams pir_params_;
  GSWEval key_gsw_;
  GSWEval data_gsw_;

  // Expands the query BFV ciphertext into a vector of BFV ciphertexts,
  // where the first DatabaseConstants::MaxFstDim many ciphertexts is the first dimension query,
  // and the rest will be used to reconstruct the RGSW ciphertexts for the other dimensions.
  std::vector<seal::Ciphertext> expand_query(size_t client_id, seal::Ciphertext &ciphertext) const;

  // we apply new techniques to avoid trivial splits on zero ciphertexts.
  // Notice that a large portion of the query is zero, and they are generated by
  // splitting some zero ciphertexts. Trivial split are the ones that split the
  // zero ciphertexts into two zero ciphertexts. However, to do this, we must
  // make sure that all the first dimension is in the same expansion sub-tree.
  // The expand query used in Cheetah is not suitable for this, though we don't
  // need special permutation for packing when using it.
  std::vector<seal::Ciphertext> fast_expand_qry(size_t client_id, seal::Ciphertext &ciphertext) const;
  std::vector<seal::Ciphertext> fast_expand_qry_with_config(
      size_t client_id, seal::Ciphertext &ciphertext, size_t useful_cnt,
      size_t expan_height) const;
  
  // high level: homomorphic matrix vector multiplication between plaintext database and query ciphertext
  // input selection_vector should stay in coefficient form.
  // output will be in coefficient form.
  std::vector<seal::Ciphertext> evaluate_first_dim(std::vector<seal::Ciphertext> &selection_vector);

  // This is a helper for evaluate the first dimension. 
  // Instead of doing a mod operation after every addition and multiplication during the matrix multiplication,
  // we delay the mod operation until the end. We also use barret reduction for the mod operation.
  void delay_modulus(std::vector<seal::Ciphertext> &result, const uint128_t *__restrict inter_res);
  
  // This is a helper for evaluate the first dimension when other_dim_sz < 16.
  // It processes ciphertexts individually without unrolling.
  void delay_modulus_small(std::vector<seal::Ciphertext> &result, const uint128_t *__restrict inter_res);
  
  // Transforms the plaintexts in the database into their NTT representation.
  // This speeds up computation but takes up more memory.  
  void preprocess_ntt();
  // Realign the database so that the first dimension calculation is in a contiguous memory.
  void realign_db();

  // Fill the intermediate_db_ with some ciphertext. We just need to allocate the memory.
  void fill_inter_res();
  seal::Plaintext encode_single_entry(const Entry &entry) const;
  void store_ntt_plaintext(const size_t index, const seal::Plaintext &plaintext);

  // write one chunk of the database to a binary file in CACHE_DIR
  void write_one_chunk(std::vector<Entry> &chunk);

  void prep_query(const std::vector<seal::Ciphertext> &fst_dim_query, std::vector<uint64_t>& query_data);

  // customized modulus switch for single mod seal::Ciphertext. (Not RNS modulus)
  // The goal is to halve the size of the ciphertext.
  void mod_switch_inplace(seal::Ciphertext &ciphertext, const uint64_t small_q);

};
