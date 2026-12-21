# Run multiple MT5 accounts on Windows

One MT5 terminal can be logged into one account at a time. mt5-fleet connects a
separate worker to each terminal. To keep four accounts connected at once, you
need four different copies of `terminal64.exe`. Two shortcuts to the same file
still point to one terminal.

**Check your prop firm's rules first.** Some firms restrict copy trading,
Expert Advisors (EAs) or identical trades across accounts. You must check what
your firm allows. mt5-fleet cannot determine that for you. Try the setup with
demo accounts first.

## 1. Give each account its own folder

Keep your first installation. For the second account, choose either method.

- **Install again.** Run your broker's MT5 installer, open **Settings** and
  choose a different installation folder, such as `C:\MT5\Acc2\`.
- **Copy an installation.** Close the source terminal. In File Explorer, copy
  its entire installation folder to `C:\MT5\Acc2\`. Check that you now have
  `C:\MT5\Acc2\terminal64.exe`. Use portable mode for this copy.

Repeat for `C:\MT5\Acc3\` and `C:\MT5\Acc4\` as needed. Use folders your
Windows account can write to, especially for portable copies.

## 2. Create a shortcut for each portable copy

Portable mode keeps terminal data and settings inside that copy's installation
folder. Set up the shortcut before opening the copy for the first time.

1. Right-click the desktop and select **New → Shortcut**.
2. Enter the following location, including the space before `/portable`.

   ```text
   "C:\MT5\Acc2\terminal64.exe" /portable
   ```

3. Select **Next**, name it **MT5 Acc2**, then select **Finish**.
4. Open the terminal with that shortcut. In MT5, choose **File → Open Data
   Folder** and verify it opens `C:\MT5\Acc2\`.
5. Repeat with the matching folder and shortcut name for each portable copy.
   Always use its shortcut so MT5 loads the same data on restart.

## 3. Sign in and verify each terminal

1. Open one terminal at a time. Choose **File → Login to Trade Account** and
   sign in to the account assigned to that folder. Enter credentials only in
   MT5. mt5-fleet never stores or sends them.
2. On a trusted computer, leave **Save password** checked in MT5 so the
   terminal can sign back in after a restart.
3. Restart the terminal using the same shortcut. Verify the active account and
   server in MT5 before enabling orders. A copied folder may still have the
   original account selected.
4. Enable **Algo Trading** on the MT5 toolbar for API orders. Under
   **Tools → Options → Expert Advisors**, also check that trading through the
   external Python API is allowed.
5. Repeat for every account. Open all the terminals together and confirm that
   each shows a different intended account.

## 4. Select the copies in mt5-fleet

In builds with the **Terminals** dialog, use **Discover** for standard
installations. Check the full path if two folders have the same name.
Discovery cannot identify portable mode. For a portable copy, choose
**Add terminal...**, select its `terminal64.exe`, give it a matching label
such as **Acc2**, and check **Portable**. Use the same manual steps with
**Portable** unchecked for a standard installation missing from the list.

Allow about **150–300 MB of RAM per terminal**. Four terminals may use
roughly 600–1,200 MB before other applications. Close unused charts to reduce
memory and CPU usage.

## Türkçe özet

Her hesap için ayrı bir MT5 klasörü kullanın. Kurulum programını yeniden
çalıştırın veya kapalı terminalin klasörünü `C:\MT5\Acc2\` gibi yazılabilir
bir konuma kopyalayın. Kopyayı `"C:\MT5\Acc2\terminal64.exe" /portable`
kısayoluyla açın. mt5-fleet'te **Add terminal...** ile ekleyip **Portable**
seçeneğini işaretleyin.

Her terminalde ilgili hesaba giriş yapın. Güvendiğiniz bilgisayarda **Save
password** seçeneğini açık bırakın. Yeniden başlattıktan sonra hesabı ve
sunucuyu doğrulayın, **Algo Trading** ile Python API işlem iznini kontrol
edin. Terminal başına yaklaşık 150–300 MB RAM ayırın ve kullanmadığınız
grafikleri kapatın. Kopya işlem, EA ve aynı işlemi birden fazla hesapta açma
konularında prop firmanızın kurallarını kendiniz kontrol edin.
