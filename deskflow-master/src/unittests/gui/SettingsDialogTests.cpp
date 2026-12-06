// SPDX-License-Identifier: GPL-2.0-only WITH LicenseRef-OpenSSL-Exception
#include "common/I18N.h"
#include "common/Settings.h"
#include "gui/dialogs/ServerConfigDialog.h"
#include "gui/dialogs/SettingsDialog.h"
#include <QComboBox>
#include <QDialogButtonBox>
#include <QFile>
#include <QGroupBox>
#include <QLineEdit>
#include <QPushButton>
#include <QRadioButton>
#include <QTemporaryDir>
#include <QtTest>

class SettingsDialogTests : public QObject
{
  Q_OBJECT
  QTemporaryDir m_directory;

private Q_SLOTS:
  void initTestCase()
  {
    QVERIFY(m_directory.isValid());
    Settings::setSettingsFile(m_directory.filePath("settings.conf"));
    Settings::setStateFile(m_directory.filePath("state.conf"));
  }

  void changesAreDraftsUntilSaved()
  {
    Settings::setValue(Settings::Security::KeySize, 2048);
    ServerConfig config;
    SettingsDialog dialog(nullptr, config);
    auto *keys = dialog.findChild<QComboBox *>("comboTlsKeyLength");
    auto *buttons = dialog.findChild<QDialogButtonBox *>();
    QVERIFY(keys && buttons);
    keys->setCurrentText("4096");
    QCOMPARE(Settings::value(Settings::Security::KeySize).toInt(), 2048);
    QVERIFY(buttons->button(QDialogButtonBox::Save)->isEnabled());
    dialog.reject();
    QCOMPARE(Settings::value(Settings::Security::KeySize).toInt(), 2048);

    SettingsDialog saved(nullptr, config);
    saved.findChild<QComboBox *>("comboTlsKeyLength")->setCurrentText("4096");
    saved.findChild<QDialogButtonBox *>()->button(QDialogButtonBox::Save)->click();
    QCOMPARE(Settings::value(Settings::Security::KeySize).toInt(), 4096);
  }

  void defaultStartupVisibility()
  {
    const bool defaultHidden = Settings::defaultValue(Settings::Gui::Autohide).toBool();
    Settings::setValue(Settings::Gui::Autohide, !defaultHidden);
    ServerConfig config;
    SettingsDialog dialog(nullptr, config);
    auto *buttons = dialog.findChild<QDialogButtonBox *>();
    auto *hidden = dialog.findChild<QRadioButton *>("rbAutoHide");
    QVERIFY(buttons && hidden);
    buttons->button(QDialogButtonBox::RestoreDefaults)->click();
    QCOMPARE(hidden->isChecked(), defaultHidden);
    QCOMPARE(Settings::value(Settings::Gui::Autohide).toBool(), !defaultHidden);
    buttons->button(QDialogButtonBox::Save)->click();
    QCOMPARE(Settings::value(Settings::Gui::Autohide).toBool(), defaultHidden);
  }

  void languagePreviewCanBeCancelled()
  {
    ServerConfig config;
    SettingsDialog dialog(nullptr, config);
    auto *languages = dialog.findChild<QComboBox *>("comboLanguage");
    QVERIFY(languages);
    QVERIFY(languages->count() >= 2);
    const auto original = I18N::currentLanguage();
    const auto saved = Settings::value(Settings::Core::Language);
    languages->setCurrentIndex((languages->currentIndex() + 1) % languages->count());
    QVERIFY(I18N::currentLanguage() != original);
    QCOMPARE(Settings::value(Settings::Core::Language), saved);
    dialog.reject();
    QCOMPARE(I18N::currentLanguage(), original);
    QCOMPARE(Settings::value(Settings::Core::Language), saved);
  }

  void externalConfigRequiresSave()
  {
    Settings::setValue(Settings::Server::ExternalConfig, false);
    const auto original = m_directory.filePath("original.conf");
    Settings::setValue(Settings::Server::ExternalConfigFile, original);
    QFile next(m_directory.filePath("next.conf"));
    QVERIFY(next.open(QIODevice::WriteOnly));
    next.close();
    ServerConfig config;
    const auto edit = [&](ServerConfigDialog &dialog) {
      dialog.findChild<QGroupBox *>("groupExternalConfig")->setChecked(true);
      dialog.findChild<QLineEdit *>("lineConfigFile")->setText(next.fileName());
    };
    ServerConfigDialog dialog(nullptr, config);
    edit(dialog);
    QCOMPARE(Settings::value(Settings::Server::ExternalConfig).toBool(), false);
    QCOMPARE(Settings::value(Settings::Server::ExternalConfigFile).toString(), original);
    QTest::keyClick(&dialog, Qt::Key_Escape);
    QCOMPARE(Settings::value(Settings::Server::ExternalConfigFile).toString(), original);
    ServerConfigDialog saved(nullptr, config);
    edit(saved);
    saved.findChild<QDialogButtonBox *>()->button(QDialogButtonBox::Save)->click();
    QCOMPARE(Settings::value(Settings::Server::ExternalConfig).toBool(), true);
    QCOMPARE(Settings::value(Settings::Server::ExternalConfigFile).toString(), next.fileName());
  }
};

QTEST_MAIN(SettingsDialogTests)
#include "SettingsDialogTests.moc"
