#include "logging.h"
#include "pir.h"
#include "server.h"
#include "socket_transport.h"

#include <arpa/inet.h>
#include <cerrno>
#include <cstring>
#include <exception>
#include <iostream>
#include <map>
#include <netinet/in.h>
#include <sstream>
#include <stdexcept>
#include <string>
#include <vector>
#include <sys/socket.h>
#include <unistd.h>

namespace {

using socket_transport::MessageType;

enum class ClientMode : uint8_t {
  Full = 0,
  Subset = 1,
  Plain = 2
};

struct ClientSession {
  ClientMode mode = ClientMode::Full;
};

void require_ok(bool ok, const std::string &what) {
  if (!ok) {
    throw std::runtime_error(what);
  }
}

void send_entry_and_response(int client_fd, const seal::Ciphertext &response,
                             const Entry &actual_entry, PirServer &server) {
  std::stringstream resp_stream;
  server.save_resp_to_stream(response, resp_stream);
  const std::string actual_entry_blob(
      reinterpret_cast<const char *>(actual_entry.data()), actual_entry.size());

  require_ok(socket_transport::send_status(client_fd, true, ""),
             "failed sending query status");
  require_ok(socket_transport::send_bytes(client_fd, resp_stream.str()),
             "failed sending response payload");
  require_ok(socket_transport::send_bytes(client_fd, actual_entry_blob),
             "failed sending direct entry payload");
}

bool handle_one_client(int client_fd, PirServer &server,
                       std::map<size_t, ClientSession> &sessions) {
  std::map<size_t, size_t> per_client_query_count;
  while (true) {
    uint8_t msg_type_raw = 0;
    if (!socket_transport::recv_u8(client_fd, msg_type_raw)) {
      return true;
    }

    const MessageType msg_type = static_cast<MessageType>(msg_type_raw);
    try {
      if (msg_type == MessageType::Setup) {
        uint8_t mode_raw = 0;
        uint64_t client_id = 0;
        std::string galois_blob;
        std::string gsw_blob;

        require_ok(socket_transport::recv_u8(client_fd, mode_raw),
                   "failed receiving client mode");
        require_ok(socket_transport::recv_u64(client_fd, client_id),
                   "failed receiving client id");
        require_ok(socket_transport::recv_bytes(client_fd, galois_blob),
                   "failed receiving galois key");
        require_ok(socket_transport::recv_bytes(client_fd, gsw_blob),
                   "failed receiving gsw key");

        std::stringstream galois_stream(galois_blob);
        std::stringstream gsw_stream(gsw_blob);
        server.set_client_galois_key(static_cast<size_t>(client_id), galois_stream);
        server.set_client_gsw_key(static_cast<size_t>(client_id), gsw_stream);

        ClientSession session;
        session.mode = (mode_raw == static_cast<uint8_t>(ClientMode::Subset))
                           ? ClientMode::Subset
                           : ClientMode::Full;
        sessions[static_cast<size_t>(client_id)] = session;
        BENCH_PRINT("[SETUP][SERVER] client_id=" << client_id
                    << " mode="
                    << ((session.mode == ClientMode::Full) ? "full" : "subset")
                    << " galois=" << galois_blob.size() << " bytes"
                    << " gsw=" << gsw_blob.size() << " bytes");

        require_ok(socket_transport::send_status(client_fd, true, ""),
                   "failed sending setup status");
      } else if (msg_type == MessageType::FullQuery) {
        uint64_t client_id = 0;
        uint64_t query_index = 0;
        std::string query_blob;

        require_ok(socket_transport::recv_u64(client_fd, client_id),
                   "failed receiving client id");
        require_ok(socket_transport::recv_u64(client_fd, query_index),
                   "failed receiving query index");
        require_ok(socket_transport::recv_bytes(client_fd, query_blob),
                   "failed receiving query payload");

        const size_t sid = static_cast<size_t>(client_id);
        const auto it = sessions.find(sid);
        if (it == sessions.end()) {
          throw std::runtime_error("client not initialized with setup phase");
        }
        if (it->second.mode != ClientMode::Full) {
          throw std::runtime_error("client setup mode is not full");
        }

        std::stringstream query_stream(query_blob);
        seal::Ciphertext response = server.make_query(sid, query_stream);
        Entry actual_entry = server.direct_get_entry(static_cast<size_t>(query_index));
        per_client_query_count[sid] += 1;
        std::stringstream resp_size_stream;
        server.save_resp_to_stream(response, resp_size_stream);
        BENCH_PRINT("[QUERY " << per_client_query_count[sid]
                    << "][SERVER][FULL] client_id=" << sid
                    << " idx=" << query_index
                    << " query_size=" << query_blob.size() << " bytes"
                    << " resp_size=" << resp_size_stream.str().size() << " bytes");
        send_entry_and_response(client_fd, response, actual_entry, server);
      } else if (msg_type == MessageType::SubsetQuery) {
        uint64_t client_id = 0;
        uint64_t subset_count = 0;
        std::string query_blob;

        require_ok(socket_transport::recv_u64(client_fd, client_id),
                   "failed receiving client id");
        require_ok(socket_transport::recv_u64(client_fd, subset_count),
                   "failed receiving subset count");

        std::vector<size_t> subset_indices(static_cast<size_t>(subset_count));
        for (size_t i = 0; i < subset_indices.size(); ++i) {
          uint64_t idx = 0;
          require_ok(socket_transport::recv_u64(client_fd, idx),
                     "failed receiving subset index");
          subset_indices[i] = static_cast<size_t>(idx);
        }
        require_ok(socket_transport::recv_bytes(client_fd, query_blob),
                   "failed receiving subset query payload");

        const size_t sid = static_cast<size_t>(client_id);
        const auto it = sessions.find(sid);
        if (it == sessions.end()) {
          throw std::runtime_error("client not initialized with setup phase");
        }
        if (it->second.mode != ClientMode::Subset) {
          throw std::runtime_error("client setup mode is not subset");
        }
        if (subset_indices.empty()) {
          throw std::runtime_error("subset query requires non-empty subset indices");
        }

        std::stringstream query_stream(query_blob);
        auto subset_server = server.create_subset_server(subset_indices);
        seal::Ciphertext response = subset_server->make_query(sid, query_stream);
        // local query index is intentionally not sent by the client in subset
        // mode, so the server cannot derive a ground-truth global index here.
        Entry actual_entry;
        per_client_query_count[sid] += 1;
        std::stringstream resp_size_stream;
        subset_server->save_resp_to_stream(response, resp_size_stream);
        BENCH_PRINT("[QUERY " << per_client_query_count[sid]
                    << "][SERVER][SUBSET] client_id=" << sid
                    << " subset_size=" << subset_indices.size()
                    << " query_size=" << query_blob.size() << " bytes"
                    << " resp_size=" << resp_size_stream.str().size() << " bytes");
        send_entry_and_response(client_fd, response, actual_entry, *subset_server);
      } else if (msg_type == MessageType::PlainSubsetQuery) {
        uint64_t subset_count = 0;
        require_ok(socket_transport::recv_u64(client_fd, subset_count),
                   "failed receiving plain subset count");

        std::vector<size_t> subset_indices(static_cast<size_t>(subset_count));
        for (size_t i = 0; i < subset_indices.size(); ++i) {
          uint64_t idx = 0;
          require_ok(socket_transport::recv_u64(client_fd, idx),
                     "failed receiving plain subset index");
          subset_indices[i] = static_cast<size_t>(idx);
        }
        if (subset_indices.empty()) {
          throw std::runtime_error("plain subset query requires non-empty subset");
        }

        std::string plain_payload;
        size_t total_bytes = 0;
        for (size_t idx : subset_indices) {
          Entry entry = server.direct_get_entry(idx);
          total_bytes += entry.size();
          plain_payload.append(reinterpret_cast<const char *>(entry.data()),
                               entry.size());
        }

        require_ok(socket_transport::send_status(client_fd, true, ""),
                   "failed sending plain subset status");
        require_ok(socket_transport::send_bytes(client_fd, plain_payload),
                   "failed sending plain subset payload");
        BENCH_PRINT("[QUERY][SERVER][PLAIN] subset_size=" << subset_indices.size()
                    << " query_size=" << (sizeof(uint64_t) * (1 + subset_indices.size()))
                    << " bytes"
                    << " resp_size=" << total_bytes << " bytes");
      } else if (msg_type == MessageType::Shutdown) {
        require_ok(socket_transport::send_status(client_fd, true, ""),
                   "failed sending shutdown status");
        return false;
      } else {
        require_ok(socket_transport::send_status(client_fd, false, "unknown message type"),
                   "failed sending error status");
      }
    } catch (const std::exception &e) {
      const std::string msg = std::string("server error: ") + e.what();
      socket_transport::send_status(client_fd, false, msg);
    }
  }
}

} // namespace

int main(int argc, char **argv) {
  const char *bind_host = (argc >= 2) ? argv[1] : "127.0.0.1";
  const int bind_port = (argc >= 3) ? std::stoi(argv[2]) : 9090;

  PirParams pir_params;
  pir_params.print_params();

  BENCH_PRINT("Initializing socket PIR server...");
  PirServer server(pir_params);
  server.gen_data();
  BENCH_PRINT("Server initialized");
  std::map<size_t, ClientSession> sessions;

  const int server_fd = socket(AF_INET, SOCK_STREAM, 0);
  if (server_fd < 0) {
    std::cerr << "socket() failed: " << std::strerror(errno) << std::endl;
    return 1;
  }

  int opt = 1;
  if (setsockopt(server_fd, SOL_SOCKET, SO_REUSEADDR, &opt, sizeof(opt)) < 0) {
    std::cerr << "setsockopt(SO_REUSEADDR) failed: " << std::strerror(errno)
              << std::endl;
    close(server_fd);
    return 1;
  }

  sockaddr_in addr{};
  addr.sin_family = AF_INET;
  addr.sin_port = htons(static_cast<uint16_t>(bind_port));
  if (inet_pton(AF_INET, bind_host, &addr.sin_addr) != 1) {
    std::cerr << "Invalid bind host: " << bind_host << std::endl;
    close(server_fd);
    return 1;
  }

  if (bind(server_fd, reinterpret_cast<sockaddr *>(&addr), sizeof(addr)) < 0) {
    std::cerr << "bind() failed: " << std::strerror(errno) << std::endl;
    close(server_fd);
    return 1;
  }

  if (listen(server_fd, 8) < 0) {
    std::cerr << "listen() failed: " << std::strerror(errno) << std::endl;
    close(server_fd);
    return 1;
  }

  BENCH_PRINT("Socket PIR server listening on " << bind_host << ":" << bind_port);

  bool keep_running = true;
  while (keep_running) {
    sockaddr_in client_addr{};
    socklen_t client_len = sizeof(client_addr);
    const int client_fd =
        accept(server_fd, reinterpret_cast<sockaddr *>(&client_addr), &client_len);
    if (client_fd < 0) {
      if (errno == EINTR) {
        continue;
      }
      std::cerr << "accept() failed: " << std::strerror(errno) << std::endl;
      break;
    }

    keep_running = handle_one_client(client_fd, server, sessions);
    close(client_fd);
  }

  close(server_fd);
  return 0;
}
