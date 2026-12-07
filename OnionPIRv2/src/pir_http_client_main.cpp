#include "client.h"
#include "logging.h"

#include <algorithm>
#include <arpa/inet.h>
#include <cctype>
#include <cerrno>
#include <cmath>
#include <cstring>
#include <iostream>
#include <map>
#include <fstream>
#include <optional>
#include <random>
#include <netinet/in.h>
#include <chrono>
#include <sstream>
#include <stdexcept>
#include <string>
#include <sys/socket.h>
#include <unistd.h>
#include <vector>

namespace {

enum class ClientMode {
  Full,
  Subset
};

struct HttpResponse {
  int status_code = 0;
  std::map<std::string, std::string> headers;
  size_t request_bytes = 0;
  size_t response_bytes = 0;
  std::string body;
};

struct PirMeta {
  uint64_t catalog_size = 0;
  size_t item_size = 0;
  std::string dp_protocol;
  double dp_epsilon = 5.0;
  // Number of OUE rounds the Rust CDN is configured for in
  // PirSubset mode. Always 1 in PirFull mode. Clients building a
  // perturbed OUE report for `/report` must use the same rounds
  // parameter so the server's compounded (p, q) debiasing applies.
  int32_t subset_rounds = 1;
  std::map<std::string, uint64_t> item_to_pir_index;
};

struct MetaFetchResult {
  PirMeta meta;
  size_t metadata_download_bytes = 0;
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
  throw std::invalid_argument("mode must be 'full' or 'subset'");
}

std::vector<std::string> parse_subset_csv(const std::string &csv) {
  std::string normalized = csv;
  std::replace(normalized.begin(), normalized.end(), ',', ' ');
  std::stringstream ss(normalized);
  std::vector<std::string> out;
  std::string token;
  while (ss >> token) {
    out.push_back(token);
  }
  if (out.empty()) {
    throw std::invalid_argument("subset mode requires a non-empty subset list");
  }
  return out;
}

std::vector<size_t> parse_subset_index_csv(const std::string &csv) {
  std::string normalized = csv;
  std::replace(normalized.begin(), normalized.end(), ',', ' ');
  std::stringstream ss(normalized);
  std::vector<size_t> out;
  std::string token;
  while (ss >> token) {
    out.push_back(static_cast<size_t>(std::stoull(token)));
  }
  if (out.empty()) {
    throw std::invalid_argument("subset mode requires a non-empty subset index list");
  }
  return out;
}

std::optional<std::string> find_option_value(int argc, char **argv,
                                             const std::string &name) {
  for (int i = 6; i + 1 < argc; ++i) {
    if (std::string(argv[i]) == name) {
      return std::string(argv[i + 1]);
    }
  }
  return std::nullopt;
}

bool has_flag(int argc, char **argv, const std::string &name) {
  return std::any_of(argv + 6, argv + argc, [&](const char *arg) {
    return std::string(arg) == name;
  });
}

void save_session_file(const std::string &path, uint64_t session_id,
                       PirClient &client) {
  std::stringstream sk_stream;
  client.save_secret_key_to_stream(sk_stream);
  std::ofstream out(path, std::ios::binary | std::ios::trunc);
  require_ok(static_cast<bool>(out), "failed to open session file for write: " + path);
  out << session_id << "\n";
  const std::string payload = sk_stream.str();
  out.write(payload.data(), static_cast<std::streamsize>(payload.size()));
  require_ok(static_cast<bool>(out), "failed to write session file: " + path);
}

std::pair<uint64_t, seal::SecretKey> load_session_file(const std::string &path,
                                                       const PirParams &params) {
  std::ifstream in(path, std::ios::binary);
  require_ok(static_cast<bool>(in), "failed to open session file: " + path);
  std::string session_line;
  std::getline(in, session_line);
  if (session_line.empty()) {
    throw std::runtime_error("session file is missing session id");
  }
  const uint64_t session_id = std::stoull(session_line);
  std::stringstream sk_stream;
  sk_stream << in.rdbuf();
  seal::SecretKey sk = PirClient::load_secret_key_from_stream(params, sk_stream);
  return {session_id, sk};
}

int connect_to_host(const std::string &host, int port) {
  const int fd = socket(AF_INET, SOCK_STREAM, 0);
  if (fd < 0) {
    throw std::runtime_error(std::string("socket() failed: ") + std::strerror(errno));
  }

  sockaddr_in addr{};
  addr.sin_family = AF_INET;
  addr.sin_port = htons(static_cast<uint16_t>(port));
  if (inet_pton(AF_INET, host.c_str(), &addr.sin_addr) != 1) {
    close(fd);
    throw std::invalid_argument("invalid IPv4 host: " + host);
  }

  if (connect(fd, reinterpret_cast<sockaddr *>(&addr), sizeof(addr)) < 0) {
    const std::string err = std::strerror(errno);
    close(fd);
    throw std::runtime_error("connect() failed: " + err);
  }
  return fd;
}

std::string trim(const std::string &value) {
  const auto begin = value.find_first_not_of(" \t\r\n");
  if (begin == std::string::npos) {
    return "";
  }
  const auto end = value.find_last_not_of(" \t\r\n");
  return value.substr(begin, end - begin + 1);
}

HttpResponse http_request(const std::string &host, int port, const std::string &method,
                          const std::string &path,
                          const std::vector<std::pair<std::string, std::string>> &headers,
                          const std::string &body) {
  const int fd = connect_to_host(host, port);

  std::ostringstream req;
  req << method << " " << path << " HTTP/1.1\r\n";
  req << "Host: " << host << ":" << port << "\r\n";
  req << "Connection: close\r\n";
  for (const auto &header : headers) {
    req << header.first << ": " << header.second << "\r\n";
  }
  req << "Content-Length: " << body.size() << "\r\n\r\n";
  const std::string request = req.str();

  size_t total_sent = 0;
  while (total_sent < request.size()) {
    const ssize_t n = send(fd, request.data() + total_sent, request.size() - total_sent, 0);
    require_ok(n >= 0, std::string("send() failed: ") + std::strerror(errno));
    total_sent += static_cast<size_t>(n);
  }
  total_sent = 0;
  while (total_sent < body.size()) {
    const ssize_t n = send(fd, body.data() + total_sent, body.size() - total_sent, 0);
    require_ok(n >= 0, std::string("send(body) failed: ") + std::strerror(errno));
    total_sent += static_cast<size_t>(n);
  }

  std::string response;
  char buffer[8192];
  while (true) {
    const ssize_t n = recv(fd, buffer, sizeof(buffer), 0);
    if (n == 0) {
      break;
    }
    require_ok(n > 0, std::string("recv() failed: ") + std::strerror(errno));
    response.append(buffer, buffer + n);
  }
  close(fd);

  const auto header_end = response.find("\r\n\r\n");
  if (header_end == std::string::npos) {
    throw std::runtime_error("invalid HTTP response: missing header terminator");
  }

  HttpResponse parsed;
  std::stringstream header_stream(response.substr(0, header_end));
  std::string status_line;
  std::getline(header_stream, status_line);
  std::stringstream status_ss(status_line);
  std::string http_version;
  status_ss >> http_version >> parsed.status_code;

  std::string line;
  while (std::getline(header_stream, line)) {
    line = trim(line);
    if (line.empty()) {
      continue;
    }
    const auto pos = line.find(':');
    if (pos == std::string::npos) {
      continue;
    }
    parsed.headers[trim(line.substr(0, pos))] = trim(line.substr(pos + 1));
  }
  parsed.request_bytes = request.size() + body.size();
  parsed.response_bytes = response.size();
  parsed.body = response.substr(header_end + 4);
  return parsed;
}

uint64_t parse_json_u64(const std::string &json, const std::string &key) {
  const std::string needle = "\"" + key + "\":";
  const auto pos = json.find(needle);
  if (pos == std::string::npos) {
    throw std::runtime_error("missing JSON field: " + key);
  }
  size_t start = pos + needle.size();
  while (start < json.size() && json[start] == ' ') {
    ++start;
  }
  size_t end = start;
  while (end < json.size() && std::isdigit(static_cast<unsigned char>(json[end]))) {
    ++end;
  }
  return std::stoull(json.substr(start, end - start));
}

std::optional<double> parse_json_f64(const std::string &json,
                                     const std::string &key) {
  const std::string needle = "\"" + key + "\":";
  const auto pos = json.find(needle);
  if (pos == std::string::npos) {
    return std::nullopt;
  }
  size_t start = pos + needle.size();
  while (start < json.size() && std::isspace(static_cast<unsigned char>(json[start]))) {
    ++start;
  }
  if (start >= json.size() || json[start] == 'n') {
    return std::nullopt;
  }
  size_t end = start;
  while (end < json.size() &&
         (std::isdigit(static_cast<unsigned char>(json[end])) ||
          json[end] == '+' || json[end] == '-' || json[end] == '.' ||
          json[end] == 'e' || json[end] == 'E')) {
    ++end;
  }
  if (start == end) {
    throw std::runtime_error("missing numeric value for JSON field: " + key);
  }
  return std::stod(json.substr(start, end - start));
}

std::optional<std::string> parse_json_string(const std::string &json,
                                             const std::string &key) {
  const std::string needle = "\"" + key + "\":";
  const auto pos = json.find(needle);
  if (pos == std::string::npos) {
    return std::nullopt;
  }
  size_t start = pos + needle.size();
  while (start < json.size() && std::isspace(static_cast<unsigned char>(json[start]))) {
    ++start;
  }
  if (start >= json.size() || json[start] == 'n') {
    return std::nullopt;
  }
  if (json[start] != '"') {
    throw std::runtime_error("expected JSON string field for key: " + key);
  }
  ++start;
  size_t end = start;
  while (end < json.size() && json[end] != '"') {
    ++end;
  }
  if (end >= json.size()) {
    throw std::runtime_error("unterminated JSON string for key: " + key);
  }
  return json.substr(start, end - start);
}

std::map<std::string, uint64_t> parse_json_u64_map(const std::string &json,
                                                   const std::string &key) {
  const std::string needle = "\"" + key + "\":{";
  const auto pos = json.find(needle);
  if (pos == std::string::npos) {
    throw std::runtime_error("missing JSON object field: " + key);
  }

  size_t cursor = pos + needle.size();
  size_t end = cursor;
  int depth = 1;
  while (end < json.size() && depth > 0) {
    if (json[end] == '{') {
      ++depth;
    } else if (json[end] == '}') {
      --depth;
    }
    ++end;
  }
  if (depth != 0) {
    throw std::runtime_error("unterminated JSON object for key: " + key);
  }

  const std::string body = json.substr(cursor, end - cursor - 1);
  std::map<std::string, uint64_t> out;
  cursor = 0;
  while (cursor < body.size()) {
    while (cursor < body.size() &&
           (std::isspace(static_cast<unsigned char>(body[cursor])) ||
            body[cursor] == ',')) {
      ++cursor;
    }
    if (cursor >= body.size()) {
      break;
    }
    if (body[cursor] != '"') {
      throw std::runtime_error("invalid JSON object key in field: " + key);
    }
    const auto key_end = body.find('"', cursor + 1);
    if (key_end == std::string::npos) {
      throw std::runtime_error("unterminated JSON object key in field: " + key);
    }
    const std::string object_key = body.substr(cursor + 1, key_end - cursor - 1);
    cursor = key_end + 1;
    while (cursor < body.size() &&
           std::isspace(static_cast<unsigned char>(body[cursor]))) {
      ++cursor;
    }
    if (cursor >= body.size() || body[cursor] != ':') {
      throw std::runtime_error("missing ':' in JSON object field: " + key);
    }
    ++cursor;
    while (cursor < body.size() &&
           std::isspace(static_cast<unsigned char>(body[cursor]))) {
      ++cursor;
    }
    const auto value_start = cursor;
    while (cursor < body.size() &&
           std::isdigit(static_cast<unsigned char>(body[cursor]))) {
      ++cursor;
    }
    if (value_start == cursor) {
      throw std::runtime_error("missing numeric value in JSON object field: " +
                               key);
    }
    out[object_key] = std::stoull(body.substr(value_start, cursor - value_start));
  }
  return out;
}

MetaFetchResult fetch_meta(const std::string &host, int port, const std::string &origin,
                           const std::optional<std::string> &tier) {
  std::string path = tier.has_value()
      ? "/pir/meta/" + *tier + "/" + origin
      : "/pir/meta/" + origin;
  HttpResponse resp = http_request(host, port, "GET", path, {}, "");
  if (resp.status_code != 200) {
    throw std::runtime_error("meta request failed: " + resp.body);
  }

  MetaFetchResult result;
  result.meta.catalog_size = parse_json_u64(resp.body, "catalog_size");
  result.meta.item_size = static_cast<size_t>(parse_json_u64(resp.body, "item_size"));
  result.meta.dp_protocol = parse_json_string(resp.body, "dp_protocol").value_or("");
  result.meta.dp_epsilon = parse_json_f64(resp.body, "dp_epsilon").value_or(5.0);
  // `subset_rounds` is new in the post-refactor meta schema; older
  // CDN builds omit it. Fall back to 1 (equivalent to single-round
  // OUE) so this client keeps working against them.
  try {
    result.meta.subset_rounds =
        static_cast<int32_t>(parse_json_u64(resp.body, "subset_rounds"));
  } catch (const std::runtime_error &) {
    result.meta.subset_rounds = 1;
  }
  if (result.meta.subset_rounds < 1) {
    result.meta.subset_rounds = 1;
  }
  result.meta.item_to_pir_index = parse_json_u64_map(resp.body, "item_to_pir_index");
  result.metadata_download_bytes = resp.body.size();
  return result;
}

uint64_t resolve_item_to_pir_index(const PirMeta &meta, const std::string &item_id) {
  const auto it = meta.item_to_pir_index.find(item_id);
  if (it == meta.item_to_pir_index.end()) {
    throw std::runtime_error("requested item is not resident in CDN PIR cache");
  }
  return it->second;
}

uint64_t setup_session(const std::string &host, int port, const std::string &origin,
                       ClientMode mode, const std::string &galois_blob,
                       const std::string &gsw_blob,
                       const std::optional<std::string> &tier) {
  std::string body = galois_blob;
  body += gsw_blob;
  std::vector<std::pair<std::string, std::string>> headers = {
      {"Content-Type", "application/octet-stream"},
      {"X-Pir-Mode", mode == ClientMode::Full ? "full" : "subset"},
      {"X-Galois-Length", std::to_string(galois_blob.size())},
  };
  std::string path = tier.has_value()
      ? "/pir/setup/" + *tier + "/" + origin
      : "/pir/setup/" + origin;
  HttpResponse resp = http_request(
      host, port, "POST", path, headers, body);
  if (resp.status_code != 200) {
    throw std::runtime_error("setup request failed: " + resp.body);
  }
  return parse_json_u64(resp.body, "session_id");
}

std::string join_subset_header(const std::vector<size_t> &subset_indices) {
  std::ostringstream oss;
  for (size_t i = 0; i < subset_indices.size(); ++i) {
    if (i != 0) {
      oss << ",";
    }
    oss << subset_indices[i];
  }
  return oss.str();
}

size_t compute_subset_max_expan_height(const PirParams &base_params) {
  size_t subset_max_expan_height = 0;
  for (size_t sz = 1; sz <= base_params.get_num_entries(); ++sz) {
    PirParams subset_params(base_params, sz);
    subset_max_expan_height =
        std::max(subset_max_expan_height, subset_params.get_expan_height());
  }
  return subset_max_expan_height;
}

// OUE parameters. When `rounds > 1`, compounds p and q across rounds
// using the same formula as the Rust side
// `OUE::new_with_rounds(epsilon, domain_size, rounds)`:
//   p = 1 - (1 - p0)^rounds
//   q = 1 - (1 - q0)^rounds
// where p0 = 0.5 and q0 = 1 / (e^eps + 1) for base OUE.
struct OueParams {
  double p;
  double q;
};

OueParams compute_oue_params(double epsilon, int32_t rounds) {
  double p0 = 0.5;
  double q0 = 1.0 / (std::exp(epsilon) + 1.0);
  if (rounds <= 1) {
    return {p0, q0};
  }
  double p = 1.0 - std::pow(1.0 - p0, static_cast<double>(rounds));
  double q = 1.0 - std::pow(1.0 - q0, static_cast<double>(rounds));
  return {p, q};
}

std::vector<uint8_t> build_dp_report_payload(const std::string &protocol,
                                             double epsilon,
                                             uint64_t domain_size,
                                             uint64_t domain_index,
                                             int32_t rounds = 1) {
  std::random_device rd;
  std::mt19937_64 rng(rd());
  const std::string proto = protocol;
  if (proto == "GRR") {
    // GRR doesn't use rounds; kept for backward compatibility with
    // older meta payloads that still advertise GRR. The Rust side
    // only supports OUE as of the mode refactor.
    const double exp_eps = std::exp(epsilon);
    const double p = exp_eps / (exp_eps + static_cast<double>(domain_size) - 1.0);
    std::uniform_real_distribution<double> dist01(0.0, 1.0);
    uint64_t out = domain_index;
    if (dist01(rng) > p) {
      std::uniform_int_distribution<uint64_t> alt_dist(0, domain_size - 2);
      out = alt_dist(rng);
      if (out >= domain_index) {
        ++out;
      }
    }
    std::vector<uint8_t> bytes(8);
    std::memcpy(bytes.data(), &out, 8);
    return bytes;
  }
  if (proto == "OUE" || proto == "RUE") {
    double p, q;
    if (proto == "OUE") {
      const OueParams params = compute_oue_params(epsilon, rounds);
      p = params.p;
      q = params.q;
    } else {
      // RUE path kept for backward compat only. Rounds ignored.
      p = 1.0 / (std::sqrt((domain_size - 1.0 + std::exp(-epsilon)) /
                           (domain_size - 1.0 + std::exp(epsilon))) +
                 1.0);
      q = 1.0 / (std::sqrt((domain_size - 1.0 + std::exp(-epsilon)) /
                           (domain_size - 1.0 + std::exp(epsilon))) *
                         std::exp(epsilon) +
                     1.0);
    }
    const size_t d = static_cast<size_t>(domain_size);
    const size_t byte_count = (d + 7) / 8;
    const uint8_t thr_q = static_cast<uint8_t>(std::clamp(q, 0.0, 1.0) * 256.0);
    const uint8_t thr_p = static_cast<uint8_t>(std::clamp(p, 0.0, 1.0) * 256.0);
    std::vector<uint8_t> packed(byte_count, 0);
    for (size_t byte_i = 0; byte_i < byte_count; ++byte_i) {
      const uint64_t r = rng();
      uint8_t out = 0;
      for (size_t bit = 0; bit < 8; ++bit) {
        const size_t i = byte_i * 8 + bit;
        if (i >= d) {
          break;
        }
        const uint8_t u = static_cast<uint8_t>((r >> (bit * 8)) & 0xFF);
        out |= static_cast<uint8_t>((u < thr_q) ? (1u << (7 - bit)) : 0u);
      }
      packed[byte_i] = out;
    }
    const size_t idx = static_cast<size_t>(domain_index);
    const size_t byte = idx >> 3;
    const uint8_t mask = static_cast<uint8_t>(0x80u >> (idx & 7));
    packed[byte] &= static_cast<uint8_t>(~mask);
    if (static_cast<uint8_t>(rng() & 0xFF) < thr_p) {
      packed[byte] |= mask;
    }
    const size_t rem = d & 7;
    if (rem != 0) {
      packed[byte_count - 1] &= static_cast<uint8_t>(0xFFu << (8 - rem));
    }
    return packed;
  }
  throw std::runtime_error("automatic full-PIR reporting is not implemented for protocol: " + protocol);
}

/// Perturb a whole subset into one OUE bit vector, using compounded
/// (p, q) for `rounds`. The math mirrors the Rust
/// `DPClient::perturb_subset`: each bit in the subset is flipped to
/// 1 with prob p; each bit outside is flipped with prob q. Both
/// sides use the same quantisation (thr = p * 256, thr = q * 256),
/// so the report distribution is identical across C++ and Rust.
std::vector<uint8_t> build_oue_subset_report(double epsilon, uint64_t domain_size,
                                             const std::vector<size_t> &subset,
                                             int32_t rounds) {
  std::random_device rd;
  std::mt19937_64 rng(rd());
  const OueParams params = compute_oue_params(epsilon, rounds);
  const size_t d = static_cast<size_t>(domain_size);
  const size_t byte_count = (d + 7) / 8;
  const uint8_t thr_q = static_cast<uint8_t>(std::clamp(params.q, 0.0, 1.0) * 256.0);
  const uint8_t thr_p = static_cast<uint8_t>(std::clamp(params.p, 0.0, 1.0) * 256.0);

  // O(1) lookup of which bits are "true" (in subset).
  std::vector<uint8_t> is_true(d, 0);
  for (size_t idx : subset) {
    if (idx < d) {
      is_true[idx] = 1;
    }
  }

  std::vector<uint8_t> packed(byte_count, 0);
  for (size_t byte_i = 0; byte_i < byte_count; ++byte_i) {
    const uint64_t r = rng();
    uint8_t out = 0;
    for (size_t bit = 0; bit < 8; ++bit) {
      const size_t i = byte_i * 8 + bit;
      if (i >= d) {
        break;
      }
      const uint8_t u = static_cast<uint8_t>((r >> (bit * 8)) & 0xFF);
      const uint8_t thr = is_true[i] ? thr_p : thr_q;
      if (u < thr) {
        out |= static_cast<uint8_t>(1u << (7 - bit));
      }
    }
    packed[byte_i] = out;
  }
  const size_t rem = d & 7;
  if (rem != 0) {
    packed[byte_count - 1] &= static_cast<uint8_t>(0xFFu << (8 - rem));
  }
  return packed;
}

/// Lowercase-hex encode a byte vector. Matches Rust's `hex_encode`
/// in `encrypted_request.rs` so server-side `hex_decode` is happy.
std::string hex_encode_bytes(const std::vector<uint8_t> &bytes) {
  static const char kHex[] = "0123456789abcdef";
  std::string out;
  out.reserve(bytes.size() * 2);
  for (uint8_t b : bytes) {
    out.push_back(kHex[(b >> 4) & 0xF]);
    out.push_back(kHex[b & 0xF]);
  }
  return out;
}

HttpResponse post_dp_report(const std::string &host, int port, const std::string &origin,
                            const std::optional<std::string> &tier,
                            const std::string &protocol,
                            const std::vector<uint8_t> &payload) {
  const std::string path = tier.has_value()
      ? "/report/" + *tier + "/" + origin
      : "/report/" + origin;
  std::vector<std::pair<std::string, std::string>> headers = {
      {"Content-Type", "application/octet-stream"},
      {"X-DP-Protocol", protocol},
  };
  return http_request(host, port, "POST", path, headers,
                      std::string(reinterpret_cast<const char *>(payload.data()), payload.size()));
}

std::string query_pir(const std::string &host, int port, const std::string &origin,
                      ClientMode mode, uint64_t session_id,
                      const std::vector<size_t> &subset_indices,
                      const std::string &query_blob,
                      const std::optional<std::string> &tier,
                      const std::string &subset_report_hex = "") {
  std::vector<std::pair<std::string, std::string>> headers = {
      {"Content-Type", "application/octet-stream"},
      {"X-Pir-Session", std::to_string(session_id)},
  };
  std::string path = tier.has_value()
      ? "/pir/query/" + *tier + "/" + origin + "/"
      : "/pir/query/" + origin + "/";
  if (mode == ClientMode::Full) {
    path += "full";
  } else {
    path += "subset";
    headers.push_back({"X-Pir-Subset", join_subset_header(subset_indices)});
    // Optional: client-perturbed OUE report over the catalog bits.
    // The server prefers this over deterministically packing the
    // true subset, so DP-LFU eviction sees a correctly-distributed
    // report (see `handlers::pir::parse_subset_report_header`).
    if (!subset_report_hex.empty()) {
      headers.push_back({"X-Pir-Subset-Report", subset_report_hex});
    }
  }

  HttpResponse resp = http_request(host, port, "POST", path, headers, query_blob);
  if (resp.status_code != 200) {
    throw std::runtime_error("query request failed: " + resp.body);
  }
  return resp.body;
}

void print_entry_preview(const Entry &entry) {
  const size_t preview_len = std::min<size_t>(entry.size(), 64);
  std::cout << "Decrypted entry size: " << entry.size() << " bytes" << std::endl;
  std::cout << "Preview: ";
  for (size_t i = 0; i < preview_len; ++i) {
    const unsigned char c = entry[i];
    if (std::isprint(c)) {
      std::cout << static_cast<char>(c);
    } else {
      std::cout << ".";
    }
  }
  if (entry.size() > preview_len) {
    std::cout << "...";
  }
  std::cout << std::endl;
}

} // namespace

int main(int argc, char **argv) {
  if (argc < 6) {
    std::cerr << "Usage:\n"
              << "  " << argv[0] << " <cdn_host> <cdn_port> <origin> full <item_key> [--tier <edge|regional|parent>] [--report-epsilon <eps>] [--no-report]\n"
              << "  " << argv[0] << " <cdn_host> <cdn_port> <origin> subset <item_key> <subset_item_csv> [--tier <edge|regional|parent>]\n"
              << "  " << argv[0] << " <cdn_host> <cdn_port> <origin> subset <item_key> <subset_index_csv> --subset-indices [--tier <edge|regional|parent>]\n";
    return 1;
  }

  try {
    const std::string cdn_host = argv[1];
    const int cdn_port = std::stoi(argv[2]);
    const std::string origin = argv[3];
    const ClientMode mode = parse_mode(argv[4]);
    const std::string desired_item_id = argv[5];
    const bool subset_indices_mode = has_flag(argc, argv, "--subset-indices");
    const bool metrics = has_flag(argc, argv, "--metrics");
    const bool no_report = has_flag(argc, argv, "--no-report");
    const auto report_epsilon_opt = find_option_value(argc, argv, "--report-epsilon");
    std::optional<uint64_t> resolved_index_opt;
    if (const auto resolved_index_str =
            find_option_value(argc, argv, "--resolved-pir-index")) {
      resolved_index_opt = std::stoull(*resolved_index_str);
    }
    const auto session_file_opt = find_option_value(argc, argv, "--session-file");
    const auto tier_opt = find_option_value(argc, argv, "--tier");
    const std::vector<std::string> subset_item_ids =
        (mode == ClientMode::Subset && !subset_indices_mode)
            ? parse_subset_csv(argc >= 7 ? argv[6] : "")
            : std::vector<std::string>{};
    const std::vector<size_t> subset_indices_from_args =
        (mode == ClientMode::Subset && subset_indices_mode)
            ? parse_subset_index_csv(argc >= 7 ? argv[6] : "")
            : std::vector<size_t>{};

    PirParams base_params;
    MetaFetchResult fetched_meta;
    double meta_ms = 0.0;
    if (!resolved_index_opt.has_value() || mode == ClientMode::Subset || mode == ClientMode::Full) {
      const auto meta_start = std::chrono::steady_clock::now();
      fetched_meta = fetch_meta(cdn_host, cdn_port, origin, tier_opt);
      meta_ms = std::chrono::duration<double, std::milli>(
                    std::chrono::steady_clock::now() - meta_start)
                    .count();
      const PirMeta &meta = fetched_meta.meta;
      if (meta.catalog_size != base_params.get_num_entries()) {
        throw std::runtime_error("catalog_size mismatch between CDN meta and OnionPIR params");
      }
      if (meta.item_size != base_params.get_entry_size()) {
        throw std::runtime_error("item_size mismatch between CDN meta and OnionPIR params");
      }
    }
    const double report_epsilon =
        report_epsilon_opt.has_value() ? std::stod(*report_epsilon_opt)
                                       : fetched_meta.meta.dp_epsilon;

    const uint64_t desired_index = resolved_index_opt.has_value()
        ? *resolved_index_opt
        : resolve_item_to_pir_index(fetched_meta.meta, desired_item_id);
    if (desired_index >= base_params.get_num_entries()) {
      throw std::runtime_error("resolved PIR index is outside PIR catalog");
    }

    size_t query_index = desired_index;
    std::vector<size_t> subset_indices;
    bool desired_in_subset = true;

    if (mode == ClientMode::Subset) {
      if (subset_indices_mode) {
        subset_indices = subset_indices_from_args;
      } else {
        subset_indices.reserve(subset_item_ids.size());
        for (const std::string &subset_item_id : subset_item_ids) {
          subset_indices.push_back(static_cast<size_t>(
              resolve_item_to_pir_index(fetched_meta.meta, subset_item_id)));
        }
      }
      const auto pos =
          std::find(subset_indices.begin(), subset_indices.end(),
                    static_cast<size_t>(desired_index));
      if (pos == subset_indices.end()) {
        desired_in_subset = false;
        query_index = 0;
      } else {
        query_index = static_cast<size_t>(std::distance(subset_indices.begin(), pos));
      }
    }

    std::unique_ptr<PirClient> client_ptr;
    uint64_t session_id = 0;
    size_t setup_upload_bytes = 0;
    double setup_ms = 0.0;
    if (session_file_opt && access(session_file_opt->c_str(), F_OK) == 0) {
      auto [loaded_session_id, secret_key] = load_session_file(*session_file_opt, base_params);
      client_ptr = std::make_unique<PirClient>(base_params, secret_key);
      session_id = loaded_session_id;
    } else {
      client_ptr = std::make_unique<PirClient>(base_params);
      std::stringstream galois_stream;
      std::stringstream gsw_stream;
      if (mode == ClientMode::Full) {
        client_ptr->create_galois_keys(galois_stream);
      } else {
        const size_t subset_max_expan_height =
            compute_subset_max_expan_height(base_params);
        client_ptr->create_galois_keys_for_expan_height(
            subset_max_expan_height, galois_stream);
      }
      PirClient::write_gsw_to_stream(client_ptr->generate_gsw_from_key(), gsw_stream);
      const std::string galois_blob = galois_stream.str();
      const std::string gsw_blob = gsw_stream.str();
      setup_upload_bytes = galois_blob.size() + gsw_blob.size();
      const auto setup_start = std::chrono::steady_clock::now();
      session_id = setup_session(
          cdn_host, cdn_port, origin, mode, galois_blob, gsw_blob, tier_opt);
      setup_ms = std::chrono::duration<double, std::milli>(
                     std::chrono::steady_clock::now() - setup_start)
                     .count();
      if (session_file_opt) {
        save_session_file(*session_file_opt, session_id, *client_ptr);
      }
    }

    PirClient &client = *client_ptr;

    seal::Ciphertext query;
    if (mode == ClientMode::Full) {
      query = client.fast_generate_query(query_index);
    } else {
      PirParams subset_params(base_params, subset_indices.size());
      query = client.fast_generate_query_with_params(subset_params, query_index);
    }

    std::stringstream query_stream;
    PirClient::write_query_to_stream(query, query_stream);
    const std::string query_blob = query_stream.str();
    const size_t query_upload_bytes = query_blob.size();

    // In subset mode, build the client-perturbed OUE report over the
    // full catalog using compounded (p, q) for subset_rounds. The
    // server ingests this (instead of the deterministic true-subset
    // bitmap) so DP-LFU debiasing is valid for rounds >= 1.
    std::string subset_report_hex;
    size_t subset_report_upload_bytes = 0;
    if (mode == ClientMode::Subset) {
      const std::vector<uint8_t> subset_report = build_oue_subset_report(
          report_epsilon, fetched_meta.meta.catalog_size, subset_indices,
          fetched_meta.meta.subset_rounds);
      subset_report_hex = hex_encode_bytes(subset_report);
      subset_report_upload_bytes = subset_report_hex.size();
    }

    const auto query_start = std::chrono::steady_clock::now();
    const std::string response_blob =
        query_pir(cdn_host, cdn_port, origin, mode, session_id, subset_indices,
                  query_blob, tier_opt, subset_report_hex);
    const auto query_rtt_ms = std::chrono::duration<double, std::milli>(
                                  std::chrono::steady_clock::now() - query_start)
                                  .count();

    size_t report_upload_bytes = 0;
    double report_rtt_ms = 0.0;
    if (mode == ClientMode::Full && !no_report && !fetched_meta.meta.dp_protocol.empty()) {
      // PirFull uses single-round OUE reports. PirSubset ingests the
      // subset query itself as the report (server-side), so no
      // explicit /report is sent here; see subset handling below.
      const std::vector<uint8_t> report_payload = build_dp_report_payload(
          fetched_meta.meta.dp_protocol, report_epsilon,
          fetched_meta.meta.catalog_size, desired_index, /*rounds=*/1);
      report_upload_bytes = report_payload.size();
      const auto report_start = std::chrono::steady_clock::now();
      HttpResponse report_response = post_dp_report(
          cdn_host, cdn_port, origin, tier_opt, fetched_meta.meta.dp_protocol, report_payload);
      report_rtt_ms = std::chrono::duration<double, std::milli>(
                          std::chrono::steady_clock::now() - report_start)
                          .count();
      if (report_response.status_code != 200) {
        throw std::runtime_error("DP report failed: " + report_response.body);
      }
    }
    // Subset mode: no separate /report POST. The client-perturbed
    // OUE report was already sent inside /pir/query/... via the
    // `X-Pir-Subset-Report` header (see build_oue_subset_report
    // earlier), so the server debias math uses the same compounded
    // (p, q) that this client just drew with.

    std::stringstream resp_stream(response_blob);
    seal::Ciphertext reconstructed = client.load_resp_from_stream(resp_stream);
    seal::Plaintext decrypted = client.decrypt_reply(reconstructed);
    Entry entry = client.get_entry_from_plaintext(query_index, decrypted);

    std::cout << "PIR query succeeded for origin='" << origin << "' mode='"
              << (mode == ClientMode::Full ? "full" : "subset")
              << "' item_key=" << desired_item_id
              << " resolved_pir_index=" << desired_index
              << " desired_in_subset=" << (desired_in_subset ? 1 : 0) << std::endl;
    if (mode == ClientMode::Subset && !desired_in_subset) {
      std::cout << "Subset note: desired item was absent from the provided subset; "
                   "the query was issued against subset position 0, so correctness "
                   "is not guaranteed."
                << std::endl;
    }
    std::cout << "Metadata download: " << fetched_meta.metadata_download_bytes
              << " bytes" << std::endl;
    std::cout << "Setup upload (one-time): " << setup_upload_bytes
              << " bytes" << std::endl;
    std::cout << "Query upload: " << query_upload_bytes << " bytes" << std::endl;
    std::cout << "Query response download: " << response_blob.size()
              << " bytes" << std::endl;
    if (report_upload_bytes > 0) {
      std::cout << "DP report upload: " << report_upload_bytes << " bytes" << std::endl;
    }
    std::cout << "DP epsilon: " << report_epsilon
              << (report_epsilon_opt.has_value() ? " (override)" : " (metadata)")
              << std::endl;
    if (subset_report_upload_bytes > 0) {
      std::cout << "Subset report upload (X-Pir-Subset-Report): "
                << subset_report_upload_bytes << " bytes (hex; subset_rounds="
                << fetched_meta.meta.subset_rounds << ")" << std::endl;
    }
    if (metrics) {
      std::cout << "METRICS"
                << " mode=" << (mode == ClientMode::Full ? "full" : "subset")
                << " origin=" << origin
                << " item_key=" << desired_item_id
                << " metadata_download_bytes=" << fetched_meta.metadata_download_bytes
                << " setup_upload_bytes=" << setup_upload_bytes
                << " query_upload_bytes=" << query_upload_bytes
                << " query_response_download_bytes=" << response_blob.size()
                << " dp_report_upload_bytes=" << report_upload_bytes
                << " subset_report_upload_bytes=" << subset_report_upload_bytes
                << " subset_rounds=" << fetched_meta.meta.subset_rounds
                << " desired_in_subset=" << (desired_in_subset ? 1 : 0)
                << " meta_ms=" << meta_ms
                << " setup_ms=" << setup_ms
                << " query_rtt_ms=" << query_rtt_ms
                << " report_rtt_ms=" << report_rtt_ms
                << " dp_protocol=" << fetched_meta.meta.dp_protocol
                << " dp_epsilon=" << report_epsilon
                << " dp_epsilon_source="
                << (report_epsilon_opt.has_value() ? "override" : "metadata")
                << std::endl;
    }
    print_entry_preview(entry);
    return 0;
  } catch (const std::exception &e) {
    std::cerr << "HTTP PIR client failed: " << e.what() << std::endl;
    return 1;
  }
}
