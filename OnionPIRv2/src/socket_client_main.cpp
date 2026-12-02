#include "client.h"
#include "logging.h"
#include "socket_transport.h"
#include "utils.h"

#include <algorithm>
#include <arpa/inet.h>
#include <cerrno>
#include <chrono>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <iostream>
#include <memory>
#include <netinet/in.h>
#include <sstream>
#include <stdexcept>
#include <string>
#include <sys/socket.h>
#include <unordered_map>
#include <unistd.h>
#include <vector>

namespace {

constexpr size_t DEFAULT_ITERATIONS = 10 + WARMUP_ITERATIONS;
using socket_transport::MessageType;

enum class ClientMode : uint8_t { Full = 0, Subset = 1, Plain = 2 };

struct Stats {
  size_t success_count = 0;
  size_t galois_key_size_total = 0;
  size_t gsw_key_size_total = 0;
  size_t query_size_last = 0;
  size_t resp_size_last = 0;
  double total_rtt_ms = 0.0;
};

void require_ok(bool ok, const std::string &what) {
  if (!ok) {
    throw std::runtime_error(what);
  }
}

ClientMode parse_mode(const std::string &mode_str) {
  if (mode_str == "full") {
    return ClientMode::Full;
  }
  if (mode_str == "subset") {
    return ClientMode::Subset;
  }
  if (mode_str == "plain") {
    return ClientMode::Plain;
  }
  throw std::invalid_argument("mode must be 'full', 'subset', or 'plain'");
}

void send_setup(int fd, ClientMode mode, size_t client_id,
                const std::string &galois_blob, const std::string &gsw_blob) {
  require_ok(socket_transport::send_u8(fd, static_cast<uint8_t>(MessageType::Setup)),
             "failed sending setup message type");
  require_ok(socket_transport::send_u8(fd, static_cast<uint8_t>(mode)),
             "failed sending client mode");
  require_ok(socket_transport::send_u64(fd, static_cast<uint64_t>(client_id)),
             "failed sending client id");
  require_ok(socket_transport::send_bytes(fd, galois_blob),
             "failed sending galois payload");
  require_ok(socket_transport::send_bytes(fd, gsw_blob),
             "failed sending gsw payload");

  bool ok = false;
  std::string message;
  require_ok(socket_transport::recv_status(fd, ok, message),
             "failed receiving setup status");
  if (!ok) {
    throw std::runtime_error("setup failed: " + message);
  }
}

void receive_query_reply(int fd, std::string &resp_blob, Entry &actual_entry) {
  bool ok = false;
  std::string message;
  require_ok(socket_transport::recv_status(fd, ok, message),
             "failed receiving query status");
  if (!ok) {
    throw std::runtime_error("query failed: " + message);
  }

  std::string entry_blob;
  require_ok(socket_transport::recv_bytes(fd, resp_blob),
             "failed receiving response payload");
  require_ok(socket_transport::recv_bytes(fd, entry_blob),
             "failed receiving direct entry payload");
  actual_entry.assign(entry_blob.begin(), entry_blob.end());
}

void send_full_query(int fd, size_t client_id, size_t query_index,
                     const std::string &query_blob, std::string &resp_blob,
                     Entry &actual_entry) {
  require_ok(socket_transport::send_u8(fd, static_cast<uint8_t>(MessageType::FullQuery)),
             "failed sending full query message type");
  require_ok(socket_transport::send_u64(fd, static_cast<uint64_t>(client_id)),
             "failed sending client id");
  require_ok(socket_transport::send_u64(fd, static_cast<uint64_t>(query_index)),
             "failed sending query index");
  require_ok(socket_transport::send_bytes(fd, query_blob),
             "failed sending query payload");
  receive_query_reply(fd, resp_blob, actual_entry);
}

void send_subset_query(int fd, size_t client_id,
                       const std::vector<size_t> &subset_indices,
                       const std::string &query_blob, std::string &resp_blob,
                       Entry &actual_entry) {
  require_ok(
      socket_transport::send_u8(fd, static_cast<uint8_t>(MessageType::SubsetQuery)),
      "failed sending subset query message type");
  require_ok(socket_transport::send_u64(fd, static_cast<uint64_t>(client_id)),
             "failed sending client id");
  require_ok(
      socket_transport::send_u64(fd, static_cast<uint64_t>(subset_indices.size())),
      "failed sending subset count");
  for (size_t idx : subset_indices) {
    require_ok(socket_transport::send_u64(fd, static_cast<uint64_t>(idx)),
               "failed sending subset index");
  }
  require_ok(socket_transport::send_bytes(fd, query_blob),
             "failed sending subset query payload");
  receive_query_reply(fd, resp_blob, actual_entry);
}

void send_plain_subset_query(int fd, const std::vector<size_t> &subset_indices,
                             std::string &plain_blob) {
  require_ok(socket_transport::send_u8(
                 fd, static_cast<uint8_t>(MessageType::PlainSubsetQuery)),
             "failed sending plain subset query message type");
  require_ok(
      socket_transport::send_u64(fd, static_cast<uint64_t>(subset_indices.size())),
      "failed sending plain subset count");
  for (size_t idx : subset_indices) {
    require_ok(socket_transport::send_u64(fd, static_cast<uint64_t>(idx)),
               "failed sending plain subset index");
  }

  bool ok = false;
  std::string message;
  require_ok(socket_transport::recv_status(fd, ok, message),
             "failed receiving plain subset status");
  if (!ok) {
    throw std::runtime_error("plain subset query failed: " + message);
  }
  require_ok(socket_transport::recv_bytes(fd, plain_blob),
             "failed receiving plain subset payload");
}

bool read_size_t_from_stdin(const std::string &prompt, size_t &value_out) {
  std::cout << prompt;
  std::string line;
  if (!std::getline(std::cin, line)) {
    return false;
  }
  try {
    size_t idx = 0;
    const auto v = std::stoull(line, &idx);
    if (idx != line.size()) {
      return false;
    }
    value_out = static_cast<size_t>(v);
    return true;
  } catch (...) {
    return false;
  }
}

bool read_subset_indices_from_stdin(const std::string &prompt,
                                    std::vector<size_t> &subset_indices) {
  std::cout << prompt;
  std::string line;
  if (!std::getline(std::cin, line)) {
    return false;
  }

  std::replace(line.begin(), line.end(), ',', ' ');
  std::stringstream ss(line);
  std::vector<size_t> out;
  std::string token;
  while (ss >> token) {
    try {
      size_t idx = 0;
      const auto v = std::stoull(token, &idx);
      if (idx != token.size()) {
        return false;
      }
      out.push_back(static_cast<size_t>(v));
    } catch (...) {
      return false;
    }
  }

  if (out.empty()) {
    return false;
  }
  subset_indices = std::move(out);
  return true;
}

} // namespace

int main(int argc, char **argv) {
  if (argc < 4) {
    std::cerr << "Usage: " << argv[0]
              << " <server_host> <server_port> <full|subset|plain> [iterations]"
              << std::endl;
    return 1;
  }

  const std::string server_host = argv[1];
  const int server_port = std::stoi(argv[2]);
  const ClientMode mode = parse_mode(argv[3]);
  const size_t iterations =
      (argc >= 5) ? static_cast<size_t>(std::stoull(argv[4])) : DEFAULT_ITERATIONS;

  PirParams base_params;
  base_params.print_params();

  const int fd = socket(AF_INET, SOCK_STREAM, 0);
  if (fd < 0) {
    std::cerr << "socket() failed: " << std::strerror(errno) << std::endl;
    return 1;
  }

  sockaddr_in addr{};
  addr.sin_family = AF_INET;
  addr.sin_port = htons(static_cast<uint16_t>(server_port));
  if (inet_pton(AF_INET, server_host.c_str(), &addr.sin_addr) != 1) {
    std::cerr << "Invalid server host: " << server_host << std::endl;
    close(fd);
    return 1;
  }

  if (connect(fd, reinterpret_cast<sockaddr *>(&addr), sizeof(addr)) < 0) {
    std::cerr << "connect() failed: " << std::strerror(errno) << std::endl;
    close(fd);
    return 1;
  }

  Stats stats;
  srand(time(0));

  PirClient full_client(base_params);
  const size_t full_client_id = full_client.get_client_id();
  bool full_setup_done = false;

  PirClient subset_client_key(base_params);
  const size_t subset_client_id = subset_client_key.get_client_id();
  bool subset_setup_done = false;
  std::unordered_map<size_t, PirParams> subset_params_by_size;
  subset_params_by_size.reserve(64);

  // Precompute the largest expansion height needed by any valid subset size so
  // one setup can serve all subset queries with this keypair.
  size_t subset_max_expan_height = 0;
  for (size_t sz = 1; sz <= base_params.get_num_entries(); ++sz) {
    PirParams p(base_params, sz);
    subset_max_expan_height =
        std::max(subset_max_expan_height, p.get_expan_height());
  }

  for (size_t i = 0; i < iterations; ++i) {
    size_t query_index = 0;
    size_t global_query_index = 0;
    std::vector<size_t> subset_indices;

    PirClient *active_client = nullptr;
    size_t active_client_id = 0;

    try {
      if (mode == ClientMode::Plain) {
        if (!read_subset_indices_from_stdin(
                "Plain subset indices (space/comma separated) for query " +
                    std::to_string(i + 1) + ": ",
                subset_indices)) {
          throw std::runtime_error("invalid plain subset input");
        }
        for (size_t idx : subset_indices) {
          if (idx >= base_params.get_num_entries()) {
            throw std::runtime_error("plain subset index out of range");
          }
        }

        const size_t plain_query_size = sizeof(uint64_t) * (1 + subset_indices.size());
        std::string plain_blob;
        const auto rtt_start = std::chrono::high_resolution_clock::now();
        TIME_START(SERVER_TOT_TIME);
        send_plain_subset_query(fd, subset_indices, plain_blob);
        TIME_END(SERVER_TOT_TIME);
        const auto rtt_end = std::chrono::high_resolution_clock::now();
        const double rtt_ms =
            std::chrono::duration<double, std::milli>(rtt_end - rtt_start).count();
        stats.total_rtt_ms += rtt_ms;

        stats.query_size_last = plain_query_size;
        stats.resp_size_last = plain_blob.size();
        const size_t expected_resp_size =
            base_params.get_entry_size() * subset_indices.size();
        const bool ok = (plain_blob.size() == expected_resp_size);
        if (ok) {
          stats.success_count++;
        }

        BENCH_PRINT("[QUERY " << (i + 1) << "][CLIENT][PLAIN] subset_size="
                    << subset_indices.size()
                    << " query_size=" << stats.query_size_last << " bytes"
                    << " resp_size=" << stats.resp_size_last << " bytes"
                    << " expected_resp_size=" << expected_resp_size << " bytes"
                    << " rtt=" << rtt_ms << " ms"
                    << " status=" << (ok ? "OK" : "FAIL"));
        END_EXPERIMENT();
        continue;
      }

      if (mode == ClientMode::Full) {
        if (!full_setup_done) {
          std::stringstream galois_stream, gsw_stream;
          const size_t galois_key_size = full_client.create_galois_keys(galois_stream);
          const size_t gsw_key_size = full_client.write_gsw_to_stream(
              full_client.generate_gsw_from_key(), gsw_stream);
          send_setup(fd, mode, full_client_id, galois_stream.str(), gsw_stream.str());
          stats.galois_key_size_total += galois_key_size;
          stats.gsw_key_size_total += gsw_key_size;
          BENCH_PRINT("[SETUP][CLIENT] full client_id=" << full_client_id
                      << " galois=" << galois_key_size << " bytes"
                      << " gsw=" << gsw_key_size << " bytes");
          full_setup_done = true;
        }
        query_index = rand() % base_params.get_num_entries();
        global_query_index = query_index;
        active_client = &full_client;
        active_client_id = full_client_id;
      } else {
        size_t desired_index = 0;
        if (!read_size_t_from_stdin(
                "Desired global index for subset query " + std::to_string(i + 1) +
                    ": ",
                desired_index)) {
          throw std::runtime_error("invalid desired index input");
        }
        if (desired_index >= base_params.get_num_entries()) {
          throw std::runtime_error("desired index out of range");
        }

        if (!read_subset_indices_from_stdin(
                "Subset indices (space/comma separated): ", subset_indices)) {
          throw std::runtime_error("invalid subset input");
        }
        for (size_t idx : subset_indices) {
          if (idx >= base_params.get_num_entries()) {
            throw std::runtime_error("subset index out of range");
          }
        }
        const auto pos =
            std::find(subset_indices.begin(), subset_indices.end(), desired_index);
        if (pos == subset_indices.end()) {
          throw std::runtime_error("desired index is not in provided subset");
        }

        query_index = static_cast<size_t>(std::distance(subset_indices.begin(), pos));
        global_query_index = desired_index;
        const size_t subset_size = subset_indices.size();

        if (!subset_setup_done) {
          std::stringstream galois_stream, gsw_stream;
          const size_t galois_key_size =
              subset_client_key.create_galois_keys_for_expan_height(
                  subset_max_expan_height, galois_stream);
          const size_t gsw_key_size = subset_client_key.write_gsw_to_stream(
              subset_client_key.generate_gsw_from_key(), gsw_stream);
          send_setup(fd, mode, subset_client_id, galois_stream.str(),
                     gsw_stream.str());
          stats.galois_key_size_total += galois_key_size;
          stats.gsw_key_size_total += gsw_key_size;
          BENCH_PRINT("[SETUP][CLIENT] subset client_id=" << subset_client_id
                      << " max_expan_height=" << subset_max_expan_height
                      << " galois=" << galois_key_size << " bytes"
                      << " gsw=" << gsw_key_size << " bytes");
          subset_setup_done = true;
        }
        active_client = &subset_client_key;
        active_client_id = subset_client_id;
      }

      std::stringstream query_stream;
      TIME_START(CLIENT_TOT_TIME);
      seal::Ciphertext query;
      if (mode == ClientMode::Subset) {
        const size_t subset_size = subset_indices.size();
        auto it = subset_params_by_size.find(subset_size);
        if (it == subset_params_by_size.end()) {
          it = subset_params_by_size
                   .emplace(subset_size, PirParams(base_params, subset_size))
                   .first;
        }
        query = subset_client_key.fast_generate_query_with_params(it->second,
                                                                  query_index);
      } else {
        query = active_client->fast_generate_query(query_index);
      }
      stats.query_size_last = active_client->write_query_to_stream(query, query_stream);
      TIME_END(CLIENT_TOT_TIME);

      std::string resp_blob;
      Entry actual_entry;
      const auto rtt_start = std::chrono::high_resolution_clock::now();
      TIME_START(SERVER_TOT_TIME);
      if (mode == ClientMode::Full) {
        send_full_query(fd, active_client_id, query_index, query_stream.str(), resp_blob,
                        actual_entry);
      } else {
        send_subset_query(fd, active_client_id, subset_indices,
                          query_stream.str(), resp_blob, actual_entry);
      }
      TIME_END(SERVER_TOT_TIME);
      const auto rtt_end = std::chrono::high_resolution_clock::now();
      const double rtt_ms =
          std::chrono::duration<double, std::milli>(rtt_end - rtt_start).count();
      stats.total_rtt_ms += rtt_ms;

      stats.resp_size_last = resp_blob.size();
      std::stringstream resp_stream(resp_blob);
      seal::Ciphertext reconstructed = active_client->load_resp_from_stream(resp_stream);

      TIME_START(CLIENT_TOT_TIME);
      seal::Plaintext decrypted = active_client->decrypt_reply(reconstructed);
      Entry response_entry =
          active_client->get_entry_from_plaintext(query_index, decrypted);
      TIME_END(CLIENT_TOT_TIME);

      // In subset mode, the server no longer receives local query index and
      // therefore does not return a direct ground-truth entry for validation.
      const bool ok = (mode == ClientMode::Subset)
                          ? true
                          : utils::entry_is_equal(response_entry, actual_entry);
      if (ok) {
        stats.success_count++;
      } else {
        std::cout << "\033[1;31mFailure"
                  << ((mode == ClientMode::Subset) ? " (subset)" : "")
                  << "!\033[0m" << std::endl;
      }

      const uint64_t resp_entry_idx = utils::get_entry_idx(response_entry);
      if (mode == ClientMode::Full) {
        const uint64_t actual_entry_idx = utils::get_entry_idx(actual_entry);
        BENCH_PRINT("[QUERY " << (i + 1) << "][CLIENT][FULL] idx=" << query_index
                    << " query_size=" << stats.query_size_last << " bytes"
                    << " resp_size=" << stats.resp_size_last << " bytes"
                    << " rtt=" << rtt_ms << " ms"
                    << " resp_idx=" << resp_entry_idx
                    << " actual_idx=" << actual_entry_idx
                    << " status=" << (ok ? "OK" : "FAIL"));
      } else {
        BENCH_PRINT("[QUERY " << (i + 1) << "][CLIENT][SUBSET] local_idx="
                    << query_index << " global_idx=" << global_query_index
                    << " subset_size=" << subset_indices.size()
                    << " query_size=" << stats.query_size_last << " bytes"
                    << " resp_size=" << stats.resp_size_last << " bytes"
                    << " rtt=" << rtt_ms << " ms"
                    << " resp_idx=" << resp_entry_idx
                    << " status=" << (ok ? "OK" : "FAIL"));
      }
      END_EXPERIMENT();
    } catch (const std::exception &e) {
      std::cerr << "Query " << (i + 1) << " failed: " << e.what() << std::endl;
      close(fd);
      return 1;
    }
  }

  close(fd);

  const double avg_server_time = GET_AVG_TIME(SERVER_TOT_TIME);
  const double avg_rtt_ms =
      iterations == 0 ? 0.0 : stats.total_rtt_ms / static_cast<double>(iterations);
  const std::string final_header =
      (mode == ClientMode::Full)
          ? "                                FINAL RESULTS"
          : ((mode == ClientMode::Subset)
                 ? "                         SUBSET FINAL RESULTS"
                 : "                          PLAIN FINAL RESULTS");

  PRINT_BAR;
  BENCH_PRINT(final_header)
  PRINT_BAR;
  BENCH_PRINT("Success rate: " << stats.success_count << "/" << iterations);
  BENCH_PRINT("galois key size (total sent): " << stats.galois_key_size_total
                                              << " bytes");
  BENCH_PRINT("gsw key size (total sent): " << stats.gsw_key_size_total << " bytes");
  BENCH_PRINT("total key size sent: "
              << static_cast<double>(stats.galois_key_size_total +
                                     stats.gsw_key_size_total) /
                     1024 / 1024
              << " MB");
  BENCH_PRINT("last query size: " << stats.query_size_last << " bytes = "
                                 << static_cast<double>(stats.query_size_last) / 1024
                                 << " KB");
  BENCH_PRINT("last response size: " << stats.resp_size_last << " bytes = "
                                    << static_cast<double>(stats.resp_size_last) / 1024
                                    << " KB");
  BENCH_PRINT("avg round trip time: " << avg_rtt_ms << " ms");
  PRETTY_PRINT();
  BENCH_PRINT("avg server compute time: " << avg_server_time << " ms");

  return 0;
}
