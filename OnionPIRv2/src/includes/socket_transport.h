#pragma once

#include <cstddef>
#include <cstdint>
#include <string>

namespace socket_transport {

enum class MessageType : uint8_t {
  Setup = 1,
  FullQuery = 2,
  SubsetQuery = 3,
  PlainSubsetQuery = 4,
  Shutdown = 5,
  Ping = 10,
  GatewaySetup = 11,
  GatewayFullQuery = 12,
  GatewaySubsetQuery = 13,
  UpdateEntry = 14,
  ClearEntry = 15,
  LoadSnapshot = 16,
  ApplyDelta = 17
};

bool send_all(int fd, const void *buf, size_t len);
bool recv_all(int fd, void *buf, size_t len);

bool send_u8(int fd, uint8_t value);
bool recv_u8(int fd, uint8_t &value);
bool send_u64(int fd, uint64_t value);
bool recv_u64(int fd, uint64_t &value);

bool send_bytes(int fd, const std::string &payload);
bool recv_bytes(int fd, std::string &payload);

bool send_status(int fd, bool ok, const std::string &message);
bool recv_status(int fd, bool &ok, std::string &message);

} // namespace socket_transport
