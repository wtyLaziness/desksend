/*
 * Deskflow -- mouse and keyboard sharing utility
 * SPDX-FileCopyrightText: (C) 2021 Synergy App Ltd
 * SPDX-License-Identifier: GPL-2.0-only WITH LicenseRef-OpenSSL-Exception
 */

#include "ComputerNameValidator.h"

#include "common/ComputerName.h"

namespace validators {

ComputerNameValidator::ComputerNameValidator(const QString &message) : IStringValidator(message)
{
  // do nothing
}

bool ComputerNameValidator::validate(const QString &input) const
{
  return deskflow::isValidComputerName(input.toStdString());
}

} // namespace validators
