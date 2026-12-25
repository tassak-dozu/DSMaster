# Kontrolcü sayfaları: genel bakış, çubuklar, tetikler, aydınlatma, ses, cihaz bilgisi ve ortak etiketler

# Ortak sayfa kontrolleri
ctrl-slider-reset-tooltip = Sıfırlamak için çift tıklayın
ctrl-output-processed = İşlenmiş
ctrl-output-raw = Ham

# Ortak seçenek etiketleri
enum-led-high = Yüksek
enum-led-medium = Orta
enum-led-low = Düşük

enum-bt-audio-auto = Otomatik
enum-bt-audio-speaker = Dahili hoparlör
enum-bt-audio-headphones = Kulaklık jakı

enum-bt-mic-auto = Otomatik
enum-bt-mic-internal = Dahili mikrofon
enum-bt-mic-headset = Kulaklık jakı

enum-trigger-off = Kapalı
enum-trigger-soft = Yumuşak
enum-trigger-rigid = Sert
enum-trigger-weapon = Silah
enum-trigger-bow = Yay
enum-trigger-slope = Eğim
enum-trigger-pulse = Nabız
enum-trigger-machine = Makineli
enum-trigger-galloping = Dörtnala
enum-trigger-custom = Özel

enum-trigger-desc-off = Motorlu direnç yok
enum-trigger-desc-soft = Hafif sürekli yay gerginliği
enum-trigger-desc-rigid = Sert sürekli yay gerginliği
enum-trigger-desc-weapon = Yarı yolda belirgin kırılma noktası
enum-trigger-desc-bow = Geri çekildikçe artan gerginlik ve geri tepme
enum-trigger-desc-slope = Hareket boyunca pürüzsüz artan direnç
enum-trigger-desc-pulse = Hızlı ritmik titreşim geri bildirimi
enum-trigger-desc-machine = Çift genlikli otomatik silah döngüsü
enum-trigger-desc-galloping = Ritmik çift darbeli dörtnala hissi
enum-trigger-desc-custom = Özel uyarlanabilir tetik parametreleri

enum-custom-trig-feedback = Geri Bildirim
enum-custom-trig-weapon = Silah
enum-custom-trig-bow = Yay
enum-custom-trig-slope = Eğim
enum-custom-trig-vibration = Titreşim
enum-custom-trig-machine = Makineli
enum-custom-trig-galloping = Dörtnala

enum-dz-radial = Dairesel
enum-dz-axial = Eksenel
enum-dz-passthrough = Doğrudan

enum-curve-linear = Doğrusal
enum-curve-quadratic = Karesel
enum-curve-cubic = Kübik
enum-curve-aggressive = Agresif

enum-lb-static = Sabit
enum-lb-breathing = Nefes
enum-lb-rainbow = Gökkuşağı
enum-lb-battery = Pil
enum-lb-trigger = Tetik
enum-lb-rumble = Titreşim

enum-mic-led-native = Yerel
enum-mic-led-off = Kapalı
enum-mic-led-solid = Sabit
enum-mic-led-pulse = Nabız

enum-gyro-off = Kapalı
enum-gyro-always = Her Zaman Açık
enum-gyro-hold-l2 = L2 Basılıyken
enum-gyro-hold-r2 = R2 Basılıyken
enum-gyro-hold-l1 = L1 Basılıyken
enum-gyro-hold-r1 = R1 Basılıyken
enum-gyro-touchpad = Dokunmatik Yüzey

enum-gyro-out-mouse = Fare
enum-gyro-out-right-stick = Sağ Çubuk

# Genel Bakış sayfası
overview-title = Genel Bakış
overview-subtitle = Uyarlanabilir tetikler, ışık çubuğu, dokunmatik yüzey ve jiroskop kontrollerine hızlı erişim
overview-reset-overrides = Geçersiz kılmaları sıfırla
overview-reset-overrides-tip = Uyarlanabilir tetikleri ve ışık çubuğunu varsayılan halinde bırak
overview-triggers-card = Uyarlanabilir tetikler ve titreşim
overview-triggers-link = Tetikler →
overview-l2-trigger = L2 tetiği
overview-r2-trigger = R2 tetiği
overview-native-resistance-hint = Yerel direnç — geçersiz kılmayı açmak için bir ön ayar seçin
overview-trigger-deadzone = Tetik ölü bölgesi
overview-hair-trigger = Hassas tetik
overview-hair-trigger-active = Tam basış %{ $percent } hareket mesafesinde ulaşılır
overview-hair-trigger-full = Tam tetik hareketi gerekir (%100)
overview-l2-pull = L2 çekişi
overview-r2-pull = R2 çekişi
overview-motors = Motorlar
overview-lighting-card = Işık çubuğu, dokunmatik yüzey ve jiroskop
overview-lighting-link = Aydınlatma →
overview-lightbar-color = Işık çubuğu rengi
overview-lightbar-native = Yerel
overview-hue-deg = Ton { $deg }°
overview-effect-mode = Efekt modu
overview-touchpad-mouse = Dokunmatik yüzey faresi
overview-touchpad-mouse-desc = Dokunmatik yüzeyi masaüstü imleci olarak kullan
overview-gyro-aim = Jiroskop nişan
overview-motion-link = Hareket →
overview-gyro-active-mode = Etkin mod: { $mode }
overview-gyro-inactive-desc = Kontrolcü hareketiyle nişan almak için L2'ye basılı tutun

# Çubuklar sayfası
sticks-title = Çubuklar ve tepki eğrileri
sticks-subtitle = Turkuaz: iç ölü bölge · Gümüş: ölü bölge karşıtı · Yeşil: dış doygunluk
sticks-swap-lr = Sol/Sağ çubukları değiştir
sticks-left-title = Sol analog çubuk
sticks-right-title = Sağ analog çubuk
sticks-copy-l-to-r = Sol → Sağ kopyala
sticks-inner-dz = İç ölü bölge
sticks-outer-dz = Dış ölü bölge
sticks-anti-dz = Ölü bölge karşıtı
sticks-dz-shape = Ölü bölge şekli
sticks-response-curve = Tepki eğrisi
sticks-axis-inversion = Eksen ters çevirme
sticks-invert-x = X'i Ters Çevir
sticks-invert-y = Y'yi Ters Çevir

# Tetikler sayfası
triggers-title = Tetikler ve titreşim
triggers-travel-card = Tetik hareketi ve eşikler
triggers-native-label = Yerel
triggers-adaptive-card = Uyarlanabilir tetik aktüatörleri
triggers-left-l2 = Sol tetik (L2)
triggers-right-r2 = Sağ tetik (R2)
triggers-native-l2-desc = Yerel L2 direnci kullanılıyor (ön ayar uygulamak için geçersiz kılmayı açın)
triggers-native-r2-desc = Yerel R2 direnci kullanılıyor (ön ayar uygulamak için geçersiz kılmayı açın)
triggers-custom-params = { $side } özel parametreleri
triggers-actuator-mode = Aktüatör modu
triggers-start-zone = Başlangıç bölgesi
triggers-end-zone = Bitiş bölgesi
triggers-strength = Güç
triggers-frequency = Frekans
triggers-tuning-card = Hassas tetik ve titreşim motorları
triggers-separate-l2-r2 = L2 ve R2'yi ayır
triggers-l2-dz = L2 ölü bölgesi
triggers-r2-dz = R2 ölü bölgesi
triggers-hair-cap = Hassas tetik sınırı
triggers-l2-hair-cap = L2 hassas sınırı
triggers-r2-hair-cap = R2 hassas sınırı
triggers-rumble-feedback = Titreşim geri bildirimi
triggers-rumble-feedback-desc = Standart oyun içi kontrolcü titreşimini etkinleştir
triggers-rumble-intensity = Titreşim şiddeti
triggers-test-motors = Motorları test et
triggers-motor-left = Sol
triggers-motor-right = Sağ
triggers-motor-both = İkisi
triggers-large-motor = Büyük motor
triggers-small-motor = Küçük motor

# Aydınlatma sayfası
lighting-title = Aydınlatma ve oyuncu LED'leri
lighting-subtitle = Işık çubuğu rengini, animasyonları, oyuncu göstergelerini ve güç tasarrufu karartmasını özelleştirin
lighting-card-title = Işık çubuğu rengi
lighting-hue = Ton
lighting-presets = Ön Ayarlar
lighting-active-output = Etkin çıkış
lighting-native-default = Yerel / oyun varsayılanı
lighting-effect-active = { $mode } efekti etkin
lighting-lightbar-off = Işık çubuğu kapalı
lighting-copy-hex-tip = Hex rengini panoya kopyala
lighting-copied-hex = { $hex } kopyalandı
lighting-brightness = Parlaklık
lighting-anim-speed = Animasyon hızı
lighting-leds-card = Oyuncu, susturma ve güç LED'leri
lighting-leds-desc = Dokunmatik yüzeyin altındaki 5-LED çubuk deseni
lighting-leds-all-off = Tümü kapalı
lighting-leds-player = Oyuncu { $num }
lighting-led-brightness = LED parlaklığı
lighting-mic-mute-led = Mikrofon susturma LED'i
lighting-low-batt-flash = Düşük pil uyarısı
lighting-low-batt-flash-desc = Eşiğin altında ışık çubuğunu kırmızı yakıp söndür
lighting-alert-threshold = Uyarı eşiği
lighting-idle-dim = Boşta karartma süresi

# Ses sayfası
audio-title = Ses ve mikrofon
audio-mic-gain = Mikrofon kazancı
audio-speaker-volume = Hoparlör sesi
audio-haptics-intensity = Titreşim yoğunluğu
audio-mic-hint-muted = Kontrolcüde susturuldu — sesi açmak için susturma tuşuna basın.
audio-mic-hint-headset = 3,5 mm kulaklık mikrofonu algılandı.
audio-mic-hint-auto = Bir uygulama DualSense mikrofonundan kayıt yaptığında otomatik açılır.
audio-mic-hint-linux-conflict = Bluetooth mikrofonu duraklatıldı: Linux kontrolcü sürücüsü sesi susturma tuşu basışı olarak algılıyor. Mikrofon için USB kullanın.
audio-mic-hint-enable-vmic = Giriş seviyesini görmek için sanal mikrofonu etkinleştirin.
audio-mic-hint-enable-cloak = Bluetooth mikrofonunu kullanmak için kontrolcü gizlemeyi etkinleştirin.
audio-mic-hint-start-test = Bir mikrofon testi başlatın veya kayıt uygulamanızda DualSense mikrofonunu seçin.
audio-mic-test-start = Mikrofonu test et
audio-mic-test-stop = Testi durdur
audio-unavailable-macos = macOS'ta kullanılamaz
audio-driver-required = Sanal ses sürücüsü gerekli
audio-cloak-recommended = Gizleme önerilir
audio-enable-cloaking = Gizlemeyi etkinleştir
audio-enable-speaker = DualSense hoparlörünü etkinleştir
audio-output-route = Çıkış yolu
audio-speaker-output = Hoparlör çıkışı
audio-test-chime = Test sesi çal
audio-enable-mic = DualSense mikrofonunu etkinleştir
audio-input-route = Giriş yolu
audio-mic-input = Mikrofon girişi
audio-bt-haptics-card = Bluetooth HD titreşim
audio-test-haptics = HD titreşimi test et
audio-a2h-title = Sesten Titreşime
audio-a2h-desc = Kontrolcüyü bilgisayar bas ve ses efektleriyle eşzamanlı titret (standart oyun titreşiminin yerini alır)
audio-haptics-output = Titreşim çıkışı

# Cihaz bilgisi sayfası
devinfo-title = Cihaz bilgisi
devinfo-subtitle = Oyun kolunun donanım yazılımı, donanım kimlikleri ve desteklenen özellikleri
devinfo-unavailable = Kullanılamıyor
devinfo-batt-full = Dolu
devinfo-batt-discharging = Pil Kullanımda
devinfo-batt-error = Sıcaklık/Voltaj Hatası
devinfo-jack-in = Jak Takılı
devinfo-no-jack = Jak Yok
devinfo-mic-muted = Mikrofon Susturuldu
devinfo-mic-ready = Mikrofon Hazır
devinfo-mic-internal = Dahili Mikrofon
devinfo-hw-card = Donanım tanılaması
devinfo-copy-info = Bilgiyi kopyala
devinfo-copied-notice = Cihaz bilgisi panoya kopyalandı
devinfo-kv-model = Kontrolcü Modeli
devinfo-kv-vidpid = VID : PID
devinfo-kv-mac = MAC Adresi
devinfo-kv-transport = Bağlantı
devinfo-kv-firmware = Yazılım Sürümü
devinfo-kv-fw-build = Yazılım Tarihi
devinfo-kv-hardware = Donanım Sürümü
devinfo-kv-battery = Pil
devinfo-kv-polling = Yoklama Hızı
devinfo-kv-conn-time = Bağlantı Süresi
devinfo-kv-idle-time = Boşta Süresi
devinfo-kv-audio-mic = Ses / Mikrofon
devinfo-cap-triggers = Uyarlanabilir Tetikler
devinfo-cap-haptics = Dokunsal Geri Bildirim
devinfo-cap-lightbar = RGB Işık Çubuğu
devinfo-cap-player-leds = Oyuncu Gösterge LED'leri
devinfo-cap-mic-led = Mikrofon Susturma LED'i
devinfo-cap-touchpad = Dokunmatik Yüzey
devinfo-cap-imu = Hareket Sensörü (IMU)
devinfo-cap-rumble = Çift Titreşim Motoru
devinfo-bt-power-card = Bluetooth gücü
devinfo-bt-disconnect-btn = Bluetooth Bağlantısını Kes
devinfo-bt-disconnected-notice = Bluetooth kontrolcü bağlantısı kesildi
devinfo-bt-disconnect-failed = Bluetooth bağlantısı kesilemedi: { $err }
devinfo-bt-auto-disconnect = Bluetooth otomatik bağlantı kesme
devinfo-bt-auto-disconnect-desc = Kontrolcünün kapanması için hareketsizlik sonrası Bluetooth bağlantısını kes
devinfo-inactivity-timeout = Hareketsizlik zaman aşımı
devinfo-timeout-mins = { $mins } dk
devinfo-caps-card = Desteklenen cihaz özellikleri

# Hareket ve tuş atama sayfası
motion-title = Hareket ve tuş atama
motion-subtitle = Jiroskop nişan, dokunmatik yüzey faresi, Flick Stick, tuş atama, makro ve turbo ayarları
motion-tab-gyro = Jiroskop ve Dokunmatik Yüzey
motion-tab-remap = Tuş Atama
motion-tab-remap-count = Tuş Atama ({ $count })

motion-gyro-card = Jiroskop nişan ve IMU
motion-gyro-mode = Etkinleştirme modu
motion-gyro-mode-desc = Kontrolcü hareketinin ne zaman nişan alacağını seçin
motion-gyro-output = Jiroskop çıkışı
motion-gyro-output-desc = Jiroskop hareketlerini masaüstü faresine veya sanal sağ çubuğa yönlendir
motion-gyro-sens = Jiroskop hassasiyeti
motion-gyro-dz = Jiroskop ölü bölgesi
motion-gyro-axes = Eksenler ve ters çevirme
motion-gyro-axes-desc = Sapma/yuvarlanma eksenlerini ve isteğe bağlı ters çevirmeyi seçin
motion-gyro-yaw = Sapma (Yaw)
motion-gyro-roll = Yuvarlanma (Roll)

motion-tp-card = Dokunmatik yüzey faresi
motion-tp-desc = Dokunmatik yüzeyi hassas masaüstü izleme dörtgeni olarak kullan
motion-tp-sens = İmleç hassasiyeti
motion-tp-gestures = Hareketler
motion-tp-scroll = 2 parmakla kaydırma
motion-tp-tap = Dokunarak tıklama
motion-tp-split = Sol/Sağ bölünmüş tık

motion-fs-card = Flick Stick (sağ çubuk)
motion-fs-desc = Kamerayı çubuk açısına hızla çevir ve fare ile yumuşakça döndür (sanal sağ çubuğu ortalar)
motion-fs-warn-mouse = Jiroskop Fareye atanmamış — Flick Stick yalnızca yatay döner; dikey nişan için jiroskopu Fareye atayın.
motion-fs-warn-off = Jiroskop nişan Kapalı — Flick Stick yalnızca yatay döner; dikey nişan için Jiroskopu (Her Zaman Açık) etkinleştirin.
motion-fs-turn-counts = 360° dönüş sayısı
motion-fs-flick-speed = Dönüş hızı
motion-fs-speed-snappy = Keskin (40ms)
motion-fs-speed-fast = Hızlı (80ms)
motion-fs-speed-smooth = Akıcı (130ms)
motion-fs-threshold = Devreye girme eşiği

motion-remap-card = Etkileşimli tuş atama
motion-remap-default-badge = 1:1 varsayılan
motion-remap-custom-badge = { $count } özelleştirildi
motion-remap-reset-all = Tümünü sıfırla
motion-remap-hint = Oyun kolu çıkışını, kısayolu, medya tuşunu veya makroyu düzenlemek için şemadaki bir etikete veya tuşa tıklayın. Basılan tuşlar yeşil renkle vurgulanır.

motion-turbo-card = Turbo ve donanım
motion-turbo-label = Turbo
motion-turbo-target = Hedef tuş
motion-turbo-target-desc = Basılı tutulduğunda seçili tuşa sabit aralıklarla tekrarlı bas
motion-turbo-listen = Seçmek için basın
motion-turbo-listening = Bir tuşa basın…
motion-turbo-tip-listening = Kontrolcünüzde bir tuşa basın veya iptal etmek için tıklayın / Esc'ye basın
motion-turbo-tip-ready = Kontrolcünüzde istediğiniz tuşa basın
motion-turbo-tip-disconnected = Basarak tuş seçmek için bir kontrolcü bağlayın
motion-turbo-rate = Tekrar hızı
motion-turbo-rate-desc = Sanal kontrolcüye gönderilen tekrarlama frekansı
motion-turbo-emu-warn = Oyunların Turbo girdilerini alabilmesi için Xbox 360, DualShock 4 veya DualSense öykünmesini etkinleştirin.

motion-inspector-title = Atama denetçisi — { $button }
motion-inspector-reset-btn = Tuşu sıfırla
motion-inspector-swap = { $button } ile değiştir
motion-inspector-disabled-off = Devre Dışı (Kapalı)
motion-inspector-record-hk = Kısayol kaydet
motion-inspector-mode-hold = Mod: Basılı Tut
motion-inspector-mode-tap = Mod: Tek Basış
motion-inspector-test = Test Et
motion-inspector-clear-action = Eylemi temizle
motion-inspector-macro-empty = Makro adımı yok — tuşları zincirlemek için + Adım kaydet'e tıklayın
motion-inspector-macro-add = + Adım kaydet
motion-inspector-macro-undo = Adımı geri al
motion-inspector-gamepad-out = Oyun kolu çıkışı
motion-inspector-out-native = Kendi yerel tuşu olarak geçer
motion-inspector-out-disabled = Sanal kontrolcüde devre dışı
motion-inspector-out-remapped = { $button } tuşuna atandı
motion-inspector-kb-section = Klavye, medya ve makro eylemi
motion-inspector-quick-hk = Hızlı kısayollar (Discord susturma/sağırlaştırma, F13–F16, ekran yakalama, değiştiriciler)
motion-inspector-media-keys = Medya tuşları
motion-inspector-macro-seq = Makro dizisi

# Hassas tetik tam adımı, tepki eğrisi etiketi, 3B jiroskop sahnesi ve kayıt bildirimleri
triggers-hair-full = Tam
sticks-curve-in-out = Giriş → Çıkış

gyro-stage-live-orientation = Canlı yönelim
gyro-stage-recenter = Ortala
gyro-stage-pitch = Eğim (Pitch)
gyro-stage-yaw = Sapma (Yaw)
gyro-stage-roll = Yuvarlanma (Roll)
gyro-stage-rotation-rate = Dönüş hızı
gyro-stage-gravity = Yerçekimi
gyro-stage-hint = Ortala, sapmayı sıfırlar ve hizalar. Jiroskop kaymasını yeniden öğrenmek için kontrolcüyü kısa süre sabit bırakın.
gyro-stage-connect-hint = USB veya Bluetooth ile DualShock 4 veya DualSense bağlayın

notice-connect-first = Önce bir kontrolcü bağlayın
notice-controller-disconnected = Kontrolcü bağlantısı kesildi
notice-turbo-set = Turbo tuşu { $button } olarak ayarlandı
notice-button-selection-cancelled = Tuş seçimi iptal edildi
notice-hotkey-cancelled = Kısayol kaydı iptal edildi
notice-hotkey-bound = { $button } → { $combo } atandı
notice-macro-step-added = { $button } için { $step }. makro adımı eklendi: { $combo }
notice-macro-full = Makro dolu (en fazla 8 adım)
notice-config-save-failed = Yapılandırma kaydedilemedi: { $err }

overview-select-zone = Ayarlamak istediğiniz bölgeyi seçin
sticks-live-readout = Giriş %{ $raw } · Çıkış %{ $output }
sticks-live-test = Test etmek için çubuğu hareket ettirin
media-volume-up = Ses +
media-volume-down = Ses −
media-mute = Sesi kapat
media-play-pause = Oynat/duraklat
media-next-track = Sonraki
media-prev-track = Önceki
motion-binding-hold = { $combo } (basılı tut)
motion-binding-macro-empty = Makro (boş)
motion-binding-macro-single = Makro: { $combo }
motion-binding-macro-count = Makro ({ $count } adım)
remap-button-cross = Çarpı
remap-button-circle = Daire
remap-button-square = Kare
remap-button-triangle = Üçgen
remap-button-options = Seçenekler
remap-button-create = Oluştur
remap-button-mic-mute = Mikrofonu sessize al
remap-button-dpad-up = Yön yukarı
remap-button-dpad-down = Yön aşağı
remap-button-dpad-left = Yön sol
remap-button-dpad-right = Yön sağ
remap-button-paddle-left = Sol arka ped
remap-button-paddle-right = Sağ arka ped
