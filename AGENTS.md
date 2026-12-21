# mt5-fleet: Ajan Çalışma Rehberi

Bu repoda üç yapay zekâ ajanı birlikte çalışır. Proje sahibi kullanıcıdır.
Koordinasyonu **Claude** yapar: görevleri dağıtır, PR'ları inceler ve
entegrasyondan sorumludur.

| Ajan | Branch | Worktree | Varsayılan alan |
|---|---|---|---|
| Claude | `agent/claude` | `../mt5-fleet-claude` | Kritik yol: worker, bridge, app akışları, risk; entegrasyon |
| Codex Astra 6.3 | `agent/codex` | `../mt5-fleet-codex` | İzole görevler (T03), kritik PR'larda bağımsız review |
| Neon | `agent/neon` | `../mt5-fleet-neon` | UI cilası ve tasarım review (T08 sonrası) |

Bu alanlar varsayılandır, sahiplik anlamına gelmez. Kapsamı her zaman size
verilen **task kartı** (`docs/tasks/Txx-*.md`) belirler.

## Başlamadan önce (her görevde)

1. Şu dosyaları oku: `AGENTS.md`, `docs/ARCHITECTURE.md`, `docs/PROTOCOL.md` ve sana verilen task kartı.
2. `git fetch origin && git status --short --branch` çalıştır. Branch'in `origin/main` ile güncel değilse
   `git rebase origin/main` yap (yalnız kendi branch'inde).
3. Değiştireceğin dosyanın güncel hâlini oku. Sohbet geçmişindeki varsayımlara güvenme.

## Altın kurallar

1. **Sözleşmeler kutsaldır.** `crates/fleet-core/src/{model,protocol,backend}.rs` ile `docs/PROTOCOL.md`
   ajanlar arasındaki ortak dildir. Bunları değiştirmen gerekiyorsa kendi PR'ında değiştirme. Önce PR
   açıklamasında ya da `docs/tasks/` altında bir not olarak **öner**, Claude onaylasın. Onaylanan değişikliği
   Claude yapar ya da açıkça sana devreder.
2. **Yalnız kendi worktree'nde çalış.** Başka bir ajanın branch'ine commit atma, onun branch'ini resetleme,
   force-push yapma.
3. **Görev kapsamında kal.** Kartta olmayan refactor, toplu yeniden adlandırma ya da format değişikliği yapma.
   Gerekli gördüğün ek işi PR açıklamasında "Öneriler" başlığıyla yaz.
4. **Para güvenliği** (ihlal = PR reddi):
   * Trade işlemleri **asla** otomatik tekrar denenmez. Tek istisna 10030 filling fallback'tir (PROTOCOL'e bak).
   * Worker çökerse yoldaki emirler "durum bilinmiyor" hatasıyla raporlanır, yeniden gönderilmez.
   * Lot her zaman aşağı yuvarlanır. Kullanıcı onayı (plan dialog) olmadan hiçbir trade op gönderilmez.
   * Şifre, login ya da token saklanmaz, loglanmaz, gönderilmez.
5. **Referans kod kopyalanmaz.** `LynXRZ/Advanced-Meta-UI` sadece fikir kaynağıdır. Kodunu kopyalama,
   uyarlayıp yapıştırma da yapma (lisansı farklı). Kendi implementasyonunu yaz.
6. **Bağımlılık eklemek onay ister.** Yeni crate ya da pip paketi gerekiyorsa PR açıklamasında gerekçesiyle iste.
   Python worker'da `MetaTrader5` ve stdlib dışında paket yok.
7. **Gizlilik.** Commit'lere, test fixture'larına ya da loglara gerçek hesap numarası, sunucu adı veya kişisel
   bilgi koyma. Örnek değer olarak `5000001`, `Demo-Server` kullan.

## Kod standartları

* Rust: `cargo fmt --all` ve `cargo clippy --workspace --all-targets -- -D warnings` temiz olmalı,
  `cargo test --workspace` geçmeli.
* `fleet-core` saftır: IO, thread, saat ya da rastgelelik yok. Her public fonksiyonun testi olur.
* Python: 3.10+, type hint, `python -m py_compile worker/mt5_worker.py` ve `python -m unittest discover worker/tests`
  geçmeli. Testler gerçek MT5 olmadan, sahte bir `MetaTrader5` modülüyle çalışır.
* Hata yutulmaz: ya kullanıcıya gösterilir (Log/Status event) ya da açıkça yorumla gerekçelendirilir.
* Commit mesajı: Conventional Commits (`feat(bridge): ...`, `fix(core): ...`, `test(worker): ...`).

## Claude'un ajanları çalıştırması

Claude ajanları CLI ile başlatabilir (`codex exec`, `opencode run`). Bu modda ajan ağ erişimi olmadan yalnız
kendi worktree'sinde çalışır ve **yerel commit** atar. Push ve PR'ı Claude yapar. `cargo` komutlarını `--offline` ile
çalıştır. Bağımlılıklar önceden indirildi; yeni bağımlılık gerekiyorsa dur ve son mesajında belirt.
Son mesajın teslim raporudur: ne yapıldı, değişen dosyalar, test komutları ve çıktıları, eksikler.

## Teslim (PR)

1. Commit'leri biriktir. Kısa aralıklarla çok sayıda push yapma.
2. `main`'e PR aç. Başlık: `[Txx] kısa açıklama`. Açıklamada şunlar olsun:
   * Ne yapıldı, hangi dosyalar neden değişti
   * Nasıl test edildi (komutlar ve çıktı özeti). Gerçek MT5'te test edilmediyse **açıkça yaz**.
   * Bilinen eksikler, riskler, sözleşme değişikliği önerileri
3. CI yeşil olmadan review istenmez.
4. Claude review eder. İstenen düzeltmeleri aynı PR'da yap. Merge'ü kullanıcı onayıyla Claude yapar.
   Ajanlar kendi PR'larını merge etmez.

## Çakışma olursa

Aynı dosyada başka bir ajanın açık PR'ı varsa (`gh pr list`), tahmin yürütüp üzerine yazma. PR açıklamasında
belirt, Claude sırayı belirler. Rebase çakışmasında karşı tarafın kodunu silerek çözme. Emin değilsen dur ve sor.

## Kurulum (bir kerelik, kullanıcı ya da Claude yapar)

```sh
git worktree add -b agent/codex ../mt5-fleet-codex origin/main
git worktree add -b agent/neon  ../mt5-fleet-neon  origin/main
git worktree add -b agent/claude ../mt5-fleet-claude origin/main
```

Worktree'ler mevcutsa yeniden oluşturma. Önce `git worktree list` ile kontrol et.
