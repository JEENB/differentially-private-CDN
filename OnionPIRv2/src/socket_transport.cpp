#include "socket_transport.h"

#include <cerrno>
#include <cstring>
#include <sys/socket.h>
#include <unistd.h>

namespace socket_transport {

bool send_all(int fd, const void *buf, size_t len) {
  const uint8_t *ptr = static_cast<const uint8_t *>(buf);
  size_t sent = 0;
  while (sent < len) {
    const ssize_t n = send(fd, ptr + sent, len - sent, 0);
    if (n == 0) {
      return false;
    }
    if (n < 0) {
      if (errno == EINTR) {
        continue;
      }
      return false;
    }
    sent += static_cast<size_t>(n);
  }
  return true;
}

bool recv_all(int fd, void *buf, size_t len) {
  uint8_t *ptr = static_cast<uint8_t *>(buf);
  size_t recvd = 0;
  while (recvd < len) {
    const ssize_t n = recv(fd, ptr + recvd, len - recvd, 0);
    if (n == 0) {
      return false;
    }
    if (n < 0) {
      if (errno == EINTR) {
        continue;
      }
      return false;
    }
    recvd += static_cast<size_t>(n);
  }
  return true;
}

bool send_u8(int fd, uint8_t value) { return send_all(fd, &value, sizeof(value)); }

bool recv_u8(int fd, uint8_t &value) { return recv_all(fd, &value, sizeof(value)); }

bool send_u64(int fd, uint64_t value) {
  uint8_t buf[8];
  for (int i = 7; i >= 0; --i) {
    buf[i] = static_cast<uint8_t>(value & 0xFFULL);
    value >>= 8;
  }
  return send_all(fd, buf, sizeof(buf));
}

bool recv_u64(int fd, uint64_t &value) {
  uint8_t buf[8];
  if (!recv_all(fd, buf, sizeof(buf))) {
    return false;
  }
  value = 0;
  for (int i = 0; i < 8; ++i) {
    value = (value << 8) | static_cast<uint64_t>(buf[i]);
  }
  return true;
}

bool send_bytes(int fd, const std::string &payload) {
  if (!send_u64(fd, static_cast<uint64_t>(payload.size()))) {
    return false;
  }
  if (payload.empty()) {
    return true;
  }
  return send_all(fd, payload.data(), payload.size());
}

bool recv_bytes(int fd, std::string &payload) {
  uint64_t len = 0;
  if (!recv_u64(fd, len)) {
    return false;
  }
  payload.assign(static_cast<size_t>(len), '\0');
  if (len == 0) {
    return true;
  }
  return recv_all(fd, payload.data(), static_cast<size_t>(len));
}

bool send_status(int fd, bool ok, const std::string &message) {
  if (!send_u8(fd, ok ? 1 : 0)) {
    return false;
  }
  return send_bytes(fd, message);
}

bool recv_status(int fd, bool &ok, std::string &message) {
  uint8_t status = 0;
  if (!recv_u8(fd, status)) {
    return false;
  }
  ok = (status != 0);
  return recv_bytes(fd, message);
}

} // namespace socket_transport
