// SPDX-License-Identifier: GPL-2.0-only WITH LicenseRef-OpenSSL-Exception
#pragma once

#include <string_view>

namespace deskflow {

inline constexpr bool isValidComputerName(std::string_view name)
{
  if (name.empty() || name.size() > 255)
    return false;

  // 允许全限定名称的末尾点。各段必须非空，连字符仅能出现在段内。
  char previous = '.';
  for (const char ch : name) {
    if (ch == '.') {
      if (previous == '.' || previous == '-')
        return false;
    } else if (ch == '-') {
      if (previous == '.')
        return false;
    } else if (!((ch >= 'A' && ch <= 'Z') || (ch >= 'a' && ch <= 'z') || (ch >= '0' && ch <= '9') || ch == '_')) {
      return false;
    }
    previous = ch;
  }
  return previous != '-';
}

} // namespace deskflow
