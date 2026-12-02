#include "logging.h"
#include "pir.h"
#include "server.h"
#include "socket_transport.h"

#include <arpa/inet.h>
#include <chrono>
#include <cerrno>
#include <cstring>
#include <exception>
#include <iostream>
#include <map>
#include <netinet/in.h>
#include <sstream>
#include <stdexcept>
#include <string>
#include <sys/socket.h>
#include <unistd.h>
#include <vector>

namespace {

using socket_transport::MessageType;

enum class ClientMode : uint8_t {
  Full = 0,
  Subset = 1
};

struct ClientSession {
  ClientMode mode = ClientMode::Full;
};

const char *mode_name(const ClientMode mode) {
  switch (mode) {
  case ClientMode::Full:
    return "full";
  case ClientMode::Subset:
    return "subset";
  }
  return "unknown";
}

const char *message_type_name(const MessageType msg_type) {
  switch (msg_type) {
  case MessageType::Ping:
    return "Ping";
  case MessageType::GatewaySetup:
    return "Setup";
  case MessageType::GatewayFullQuery:
    return "FullQuery";
  case MessageType::GatewaySubsetQuery:
    return "SubsetQuery";
  case MessageType::UpdateEntry:
    return "UpdateEntry";
  case MessageType::ClearEntry:
    return "ClearEntry";
  case MessageType::LoadSnapshot:
    return "LoadSnapshot";
  case MessageType::ApplyDelta:
    return "ApplyDelta";
  default:
    return "Unknown";
  }
}

void require_ok(bool ok, const std::string &what) {
  if (!ok) {
    throw std::runtime_error(what);
  }
}

std::string serialize_response(PirServer &server, const seal::Ciphertext &response) {
  std::stringstream resp_stream;
  server.save_resp_to_stream(response, resp_stream);
  return resp_stream.str();
}

bool handle_one_client(int client_fd, PirServer &server,
                       std::map<size_t, ClientSession> &sessions,
                       const uint64_t boot_id,
                       const std::string &client_label) {
  while (true) {
    uint8_t msg_type_raw = 0;
    if (!socket_transport::recv_u8(client_fd, msg_type_raw)) {
      BENCH_PRINT("[GATEWAY][DISCONNECT] client=" << client_label);
      return true;
    }

    const MessageType msg_type = static_cast<MessageType>(msg_type_raw);
    try {
      BENCH_PRINT("[GATEWAY][REQUEST] client=" << client_label
                  << " type=" << message_type_name(msg_type));
      if (msg_type == MessageType::Ping) {
        require_ok(socket_transport::send_status(client_fd, true, ""),
                   "failed sending ping status");
        require_ok(socket_transport::send_u64(client_fd, boot_id),
                   "failed sending boot id");
        require_ok(socket_transport::send_u64(client_fd,
                                              static_cast<uint64_t>(server.catalog_size())),
                   "failed sending catalog size");
        require_ok(socket_transport::send_u64(client_fd,
                                              static_cast<uint64_t>(server.item_size())),
                   "failed sending item size");
        BENCH_PRINT("[GATEWAY][PING] client=" << client_label
                    << " boot_id=" << boot_id
                    << " catalog_size=" << server.catalog_size()
                    << " item_size=" << server.item_size());
      } else if (msg_type == MessageType::GatewaySetup) {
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
        BENCH_PRINT("[GATEWAY][SETUP] client=" << client_label
                    << " session_id=" << client_id
                    << " mode=" << mode_name(session.mode)
                    << " galois_bytes=" << galois_blob.size()
                    << " gsw_bytes=" << gsw_blob.size());
        require_ok(socket_transport::send_status(client_fd, true, ""),
                   "failed sending setup status");
      } else if (msg_type == MessageType::GatewayFullQuery) {
        uint64_t client_id = 0;
        std::string query_blob;
        require_ok(socket_transport::recv_u64(client_fd, client_id),
                   "failed receiving client id");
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
        const std::string resp_blob = serialize_response(server, response);
        BENCH_PRINT("[GATEWAY][FULL] client=" << client_label
                    << " session_id=" << client_id
                    << " query_bytes=" << query_blob.size()
                    << " response_bytes=" << resp_blob.size());
        require_ok(socket_transport::send_status(client_fd, true, ""),
                   "failed sending full query status");
        require_ok(socket_transport::send_bytes(client_fd, resp_blob),
                   "failed sending full query response");
      } else if (msg_type == MessageType::GatewaySubsetQuery) {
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

        std::stringstream query_stream(query_blob);
        auto subset_server = server.create_subset_server(subset_indices);
        seal::Ciphertext response = subset_server->make_query(sid, query_stream);
        const std::string resp_blob = serialize_response(*subset_server, response);
        BENCH_PRINT("[GATEWAY][SUBSET] client=" << client_label
                    << " session_id=" << client_id
                    << " subset_size=" << subset_indices.size()
                    << " query_bytes=" << query_blob.size()
                    << " response_bytes=" << resp_blob.size());
        require_ok(socket_transport::send_status(client_fd, true, ""),
                   "failed sending subset query status");
        require_ok(socket_transport::send_bytes(client_fd, resp_blob),
                   "failed sending subset query response");
      } else if (msg_type == MessageType::UpdateEntry) {
        uint64_t logical_index = 0;
        std::string entry_blob;
        require_ok(socket_transport::recv_u64(client_fd, logical_index),
                   "failed receiving logical index");
        require_ok(socket_transport::recv_bytes(client_fd, entry_blob),
                   "failed receiving entry payload");
        Entry entry(entry_blob.begin(), entry_blob.end());
        server.set_entry(static_cast<size_t>(logical_index), entry);
        BENCH_PRINT("[GATEWAY][UPDATE] client=" << client_label
                    << " slot=" << logical_index
                    << " entry_bytes=" << entry_blob.size());
        require_ok(socket_transport::send_status(client_fd, true, ""),
                   "failed sending update status");
      } else if (msg_type == MessageType::ClearEntry) {
        uint64_t logical_index = 0;
        require_ok(socket_transport::recv_u64(client_fd, logical_index),
                   "failed receiving logical index");
        server.clear_entry(static_cast<size_t>(logical_index));
        BENCH_PRINT("[GATEWAY][CLEAR] client=" << client_label
                    << " slot=" << logical_index);
        require_ok(socket_transport::send_status(client_fd, true, ""),
                   "failed sending clear status");
      } else if (msg_type == MessageType::LoadSnapshot) {
        uint64_t entry_count = 0;
        require_ok(socket_transport::recv_u64(client_fd, entry_count),
                   "failed receiving snapshot entry count");
        server.clear_all_entries();
        for (uint64_t i = 0; i < entry_count; ++i) {
          uint64_t logical_index = 0;
          std::string entry_blob;
          require_ok(socket_transport::recv_u64(client_fd, logical_index),
                     "failed receiving snapshot logical index");
          require_ok(socket_transport::recv_bytes(client_fd, entry_blob),
                     "failed receiving snapshot entry");
          Entry entry(entry_blob.begin(), entry_blob.end());
          server.set_entry(static_cast<size_t>(logical_index), entry);
        }
        BENCH_PRINT("[GATEWAY][SNAPSHOT] client=" << client_label
                    << " entry_count=" << entry_count);
        require_ok(socket_transport::send_status(client_fd, true, ""),
                   "failed sending snapshot status");
      } else if (msg_type == MessageType::ApplyDelta) {
        uint64_t clear_count = 0;
        uint64_t update_count = 0;
        require_ok(socket_transport::recv_u64(client_fd, clear_count),
                   "failed receiving delta clear count");
        std::vector<uint64_t> cleared_slots(static_cast<size_t>(clear_count));
        for (size_t i = 0; i < cleared_slots.size(); ++i) {
          require_ok(socket_transport::recv_u64(client_fd, cleared_slots[i]),
                     "failed receiving delta clear slot");
        }

        require_ok(socket_transport::recv_u64(client_fd, update_count),
                   "failed receiving delta update count");
        std::vector<std::pair<uint64_t, std::string>> updated_entries;
        updated_entries.reserve(static_cast<size_t>(update_count));
        for (uint64_t i = 0; i < update_count; ++i) {
          uint64_t logical_index = 0;
          std::string entry_blob;
          require_ok(socket_transport::recv_u64(client_fd, logical_index),
                     "failed receiving delta update logical index");
          require_ok(socket_transport::recv_bytes(client_fd, entry_blob),
                     "failed receiving delta update payload");
          updated_entries.emplace_back(logical_index, std::move(entry_blob));
        }

        for (uint64_t logical_index : cleared_slots) {
          server.clear_entry(static_cast<size_t>(logical_index));
        }
        for (const auto &[logical_index, entry_blob] : updated_entries) {
          Entry entry(entry_blob.begin(), entry_blob.end());
          server.set_entry(static_cast<size_t>(logical_index), entry);
        }

        BENCH_PRINT("[GATEWAY][DELTA] client=" << client_label
                    << " clears=" << clear_count
                    << " updates=" << update_count);
        require_ok(socket_transport::send_status(client_fd, true, ""),
                   "failed sending delta status");
      } else {
        require_ok(socket_transport::send_status(client_fd, false, "unknown message type"),
                   "failed sending error status");
      }
    } catch (const std::exception &e) {
      const std::string msg = std::string("gateway error: ") + e.what();
      BENCH_PRINT("[GATEWAY][ERROR] client=" << client_label << " " << msg);
      socket_transport::send_status(client_fd, false, msg);
    }
  }
}

} // namespace

int main(int argc, char **argv) {
  const char *bind_host = (argc >= 2) ? argv[1] : "127.0.0.1";
  const int bind_port = (argc >= 3) ? std::stoi(argv[2]) : 9091;
  const uint64_t boot_id = static_cast<uint64_t>(
      std::chrono::steady_clock::now().time_since_epoch().count());

  PirParams pir_params;
  PirServer server(pir_params, false, false, true);
  server.initialize_empty_database();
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
  if (listen(server_fd, 16) < 0) {
    std::cerr << "listen() failed: " << std::strerror(errno) << std::endl;
    close(server_fd);
    return 1;
  }

  BENCH_PRINT("OnionPIR gateway listening on " << bind_host << ":" << bind_port
              << " catalog_size=" << server.catalog_size()
              << " item_size=" << server.item_size());

  while (true) {
    sockaddr_in client_addr{};
    socklen_t client_len = sizeof(client_addr);
    const int client_fd =
        accept(server_fd, reinterpret_cast<sockaddr *>(&client_addr), &client_len);
    if (client_fd < 0) {
      std::cerr << "accept() failed: " << std::strerror(errno) << std::endl;
      continue;
    }

    char client_ip[INET_ADDRSTRLEN] = {0};
    const char *client_ip_ptr =
        inet_ntop(AF_INET, &client_addr.sin_addr, client_ip, sizeof(client_ip));
    std::ostringstream client_label;
    client_label << (client_ip_ptr ? client_ip_ptr : "unknown") << ":"
                 << ntohs(client_addr.sin_port);
    BENCH_PRINT("[GATEWAY][CONNECT] client=" << client_label.str());

    const bool keep_running =
        handle_one_client(client_fd, server, sessions, boot_id, client_label.str());
    close(client_fd);
    if (!keep_running) {
      break;
    }
  }

  close(server_fd);
  return 0;
}
