// The Features page's copy in English and Arabic. Every claim is in README.md,
// docs/ or the command reference; docs/parity.md says how each one is tested.
import type { Locale } from "./i18n";

type Items = [name: string, text: string][];
interface Section {
  menu: string;
  title: string;
  lead: string;
  items: Items;
  /** The docs page with the details. */
  more: [label: string, url: string];
}

const en = {
  title: "Features · Jidr",
  description:
    "What Jidr does: virtual Android devices on Mac, Linux and Windows, Shell root and Magisk, GPS, network and sensor simulation, snapshots, logcat, iOS simulators, a CLI and an MCP server.",
  heading: "Everything Jidr does",
  lead: "One desktop app, one command line and one MCP server for virtual Android devices, phones on USB and, on a Mac, iOS simulators.",
  jump: "On this page",
  sections: {
    devices: {
      menu: "Devices",
      title: "Devices that fit your machine",
      lead: "Make a phone or a tablet from Google's own emulator images and keep it next to the ones you already have.",
      items: [
        ["Android 10 to 17", "API 29 to 37, minor versions included, as Google APIs, Play Store or plain AOSP images."],
        ["Hardware you choose", "Start from a profile, or set the memory, cores, screen size and density yourself."],
        ["Clones", "Copy a device before you break it, with one of its snapshots if you like."],
        ["Quick boot and hibernate", "Stopping saves the device, and the next start resumes it. Hibernate frees its memory and comes back in seconds."],
        ["A memory budget", "Jidr counts what each running device uses, and holds back one more that wouldn't fit unless you insist."],
        ["Phones on USB", "Android phones with USB debugging on sit in the same list: screen, installs, files, logcat and a shell."],
      ],
      more: ["Getting started", "/docs/getting-started/"],
    },
    root: {
      menu: "Root",
      title: "Root as a setting",
      lead: "Pick a root mode for each device. Jidr does the work, checks the result, and puts the device back when you change your mind.",
      items: [
        ["Shell root", "adb root, applied again after every boot, on Google APIs and AOSP images."],
        ["Full root", "Magisk, patched into the device's own copy of the boot image and checked with su -c id."],
        ["Modules", "Drop a Magisk or Zygisk zip on the device. Jidr installs it, reboots and checks that Magisk loaded it."],
        ["Trusted certificates", "Add Burp's or mitmproxy's CA to the system store, on Android 14 and later too."],
        ["A writable /system", "For Shell-root devices on Android 12 and later."],
        ["Build properties", "Change the model, brand and fingerprint a Full-root device reports."],
      ],
      more: ["Root modes", "/docs/root/"],
      note: "No emulator passes Play Integrity, rooted or not. Full root on Play Store images is a guided beta.",
      imageAlt: "Jidr's Rooted sheet: su -c id answered uid 0, Magisk 30.7 installed, boot image patched with the original kept, 5 of 5 steps in 58 seconds",
    },
    simulate: {
      menu: "Simulation",
      title: "The world outside the office",
      lead: "Send the device across town, into a tunnel or down to 5% battery, from a panel next to the screen or from a script.",
      items: [
        ["Location and routes", "Set a point, or play a GPX or KML route, with pause, speed and loop."],
        ["Slow networks", "Speed and delay from LTE down to GSM, plus Wi-Fi, mobile data and signal bars."],
        ["Broken networks", "Packet loss, slow DNS and failing DNS, on rooted devices with Android 12 or later."],
        ["Calls and SMS", "Ring the device, hang up, or send it a message."],
        ["Battery and sensors", "Level, charging, rotation, motion, light, temperature, pressure, humidity and proximity."],
        ["Fingerprint", "A finger that matches, one that doesn't, and the awkward ones: dirty, partial, too fast."],
        ["Camera", "Your webcam as the device's camera."],
        ["Microphone", "A WAV file played into the microphone, for voice input and calls."],
      ],
      more: ["CLI reference", "/docs/cli/"],
      panels: { gps: "Jidr's GPS panel: a map with a route playing at 2×", network: "Jidr's network panel: speed profiles from full speed to GSM", sensors: "Jidr's sensors panel: rotation, motion, light and temperature" },
    },
    capture: {
      menu: "Debugging",
      title: "See what happened, then do it again",
      lead: "The device window has your keyboard and mouse, and the tools you reach for when something breaks.",
      items: [
        ["Logcat", "Live, with level and text filters, right under the screen."],
        ["Drag and drop", "Drop an APK to install it, or a file to copy it over."],
        ["Screenshots and recordings", "PNG, and video with the device's sound."],
        ["Snapshots", "Save a state and go back to it. Each one remembers its root mode, so a restore can't break the device."],
        ["HTTP proxy", "Point the device at Burp or mitmproxy in one step."],
        ["Synced folders", "Keep a folder on your computer copied to the device while you work on it."],
      ],
      more: ["CLI reference", "/docs/cli/"],
      imageAlt: "A device window in Jidr with logcat open below the screen, showing a fatal exception",
    },
    ios: {
      menu: "iOS",
      title: "iOS simulators, slimmed",
      lead: "On a Mac with Xcode, your simulators sit next to your Android devices, and take the same taps, installs and screenshots.",
      items: [
        ["About 1 GB each", "Slim turns off about 170 background services a test doesn't need, so a simulator uses about 1 GB instead of about 4. Needs iOS 18.5 or later."],
        ["One per session", "Lease a fresh simulator for a test or an agent. It's deleted when the lease ends."],
        ["Driven from anywhere", "Tap, swipe, type and read the UI tree from the app, the CLI or an agent."],
      ],
      more: ["iOS simulators", "/docs/ios-simulators/"],
    },
    automate: {
      menu: "CLI and agents",
      title: "Every button is also a command",
      lead: "The app, the command line and the MCP server share one engine, so whatever you can click, a script or an agent can do.",
      items: [
        ["Made for CI", "JSON output, stable exit codes, and no window needed."],
        ["Agents over MCP", "Claude and other clients can look at the screen, tap, type, read the UI tree and the log."],
        ["A leash", "An agent can't wipe or delete a device it didn't create, unless you allow it."],
        ["Throwaway devices", "Prepare one device as a base, then hand out clones that start in seconds and disappear after."],
        ["Remote hosts (beta)", "Run the devices on another Mac or Linux machine and use them from this one, over ssh or TLS."],
        ["Skills", "Ready-made instructions that teach Claude Code, Cursor and Codex to use Jidr."],
      ],
      more: ["AI agents (MCP)", "/docs/mcp/"],
      imageAlt: "Jidr's Library with an agent pool: two leased clones of a base device, and a memory budget showing room for one more",
    },
  } satisfies Record<string, Section & Record<string, unknown>>,
  platforms: {
    menu: "Platforms",
    title: "Mac, Linux and Windows, side by side",
    head: ["", "Mac", "Linux", "Windows"],
    rows: [
      ["You need", "macOS 14 or later, Apple Silicon", "x86_64, KVM, glibc 2.35 or later", "Windows 11 on x64, Windows Hypervisor Platform"],
      ["Comes as", "DMG, Homebrew", "AppImage, .deb, tarball", "MSI, winget, zip (command line only)"],
      ["App, CLI, MCP server", "Yes", "Yes", "Yes"],
      ["Shell root and Full root", "Yes", "Yes", "Yes"],
      ["Android images", "arm64", "x86_64", "x86_64"],
      ["Device recordings", "MP4", "WebM, up to 3 minutes", "WebM, up to 3 minutes"],
      ["iOS simulators", "Yes, with Xcode", "No", "No"],
    ],
    note: "The app speaks English, العربية, Español, 简体中文 and Português (Brasil).",
    get: "Get Jidr",
    compare: "Compare with Genymotion",
  },
};

export type Features = typeof en;

const ar: Features = {
  title: "الميزات · جذر",
  description:
    "ما يقدمه جذر (Jidr): أجهزة أندرويد افتراضية على ماك ولينكس وويندوز، وجذر Shell وMagisk، ومحاكاة GPS والشبكة والحسّاسات، واللقطات، وlogcat، ومحاكيات iOS، وسطر أوامر، وخادم MCP.",
  heading: "كل ما يقدمه جذر",
  lead: "تطبيق واحد وسطر أوامر واحد وخادم MCP واحد لأجهزة أندرويد الافتراضية والهواتف الموصولة عبر USB، ولمحاكيات iOS على ماك.",
  jump: "في هذه الصفحة",
  sections: {
    devices: {
      menu: "الأجهزة",
      title: "أجهزة تناسب حاسوبك",
      lead: "أنشئ هاتفًا أو جهازًا لوحيًا من صور المحاكي الرسمية من Google، وضعه إلى جانب أجهزتك الأخرى.",
      items: [
        ["من أندرويد 10 إلى 17", "من API 29 إلى 37 مع الإصدارات الفرعية، بصور Google APIs أو Play Store أو AOSP."],
        ["عتاد تختاره", "ابدأ من ملف جاهز، أو حدّد الذاكرة والأنوية ومقاس الشاشة وكثافتها بنفسك."],
        ["النسخ", "انسخ الجهاز قبل أن تجرّب عليه، مع إحدى لقطاته إن أردت."],
        ["الإقلاع السريع والإسبات", "يُحفظ الجهاز عند إيقافه ويُستأنف عند تشغيله. والإسبات يحرّر ذاكرته ويعيده في ثوانٍ."],
        ["ميزانية للذاكرة", "يحسب جذر ما يستهلكه كل جهاز، ويمنع تشغيل جهاز لا تتسع له الذاكرة إلا إذا أصررت."],
        ["الهواتف عبر USB", "هواتف أندرويد المفعَّل فيها تصحيح USB في القائمة نفسها: الشاشة والتثبيت والملفات وlogcat وShell."],
      ],
      more: ["البدء (بالإنجليزية)", "/docs/getting-started/"],
    },
    root: {
      menu: "الجذر",
      title: "الجذر مجرد إعداد",
      lead: "اختر وضع الجذر لكل جهاز. يتولى جذر العمل ويتحقق من النتيجة، ويعيد الجهاز كما كان متى غيّرت رأيك.",
      items: [
        ["جذر Shell", "adb root يُطبَّق من جديد بعد كل إقلاع، على صور Google APIs وAOSP."],
        ["جذر كامل", "يُرقَّع Magisk في نسخة الجهاز الخاصة من صورة الإقلاع، ويُتحقَّق منه بـ su -c id."],
        ["الوحدات", "أفلت ملف zip لوحدة Magisk أو Zygisk على الجهاز، فيثبّتها جذر ويعيد التشغيل ويتأكد من أن Magisk حمّلها."],
        ["شهادات موثوقة", "أضف شهادة Burp أو mitmproxy إلى مخزن النظام، حتى على أندرويد 14 فأحدث."],
        ["ملفات ‎/system قابلة للكتابة", "للأجهزة ذات جذر Shell على أندرويد 12 فأحدث."],
        ["خصائص البناء", "غيّر الطراز والعلامة والبصمة التي يعلنها جهاز بجذر كامل."],
      ],
      more: ["أوضاع الجذر (بالإنجليزية)", "/docs/root/"],
      note: "لا يجتاز أي محاكٍ فحص Play Integrity، بجذر أو من دونه. والجذر الكامل على صور Play Store ميزة تجريبية بخطوات موجَّهة.",
      imageAlt: "نافذة Rooted في جذر: أجاب su -c id بـ uid 0، وMagisk 30.7 مثبَّت، وصورة الإقلاع مرقَّعة مع الاحتفاظ بالأصلية، و5 من 5 خطوات في 58 ثانية",
    },
    simulate: {
      menu: "المحاكاة",
      title: "العالم خارج المكتب",
      lead: "خذ الجهاز في جولة عبر المدينة، أو إلى نفق بلا شبكة، أو إلى بطارية 5%، من لوحة بجانب الشاشة أو من سكربت.",
      items: [
        ["الموقع والمسارات", "حدّد نقطة، أو شغّل مسار GPX أو KML مع إيقاف مؤقت وسرعة وتكرار."],
        ["شبكات بطيئة", "سرعة وتأخير من LTE حتى GSM، مع Wi-Fi وبيانات الهاتف وقوة الإشارة."],
        ["شبكات معطوبة", "فقدان الحزم وبطء DNS وتعطّله، على الأجهزة ذات صلاحيات الجذر بأندرويد 12 فأحدث."],
        ["المكالمات والرسائل", "اتصل بالجهاز أو أنهِ المكالمة أو أرسل إليه رسالة SMS."],
        ["البطارية والحسّاسات", "المستوى والشحن والتدوير والحركة والإضاءة والحرارة والضغط والرطوبة والقرب."],
        ["البصمة", "إصبع مطابق وآخر غير مطابق، والحالات المزعجة: متسخ أو جزئي أو سريع جدًا."],
        ["الكاميرا", "كاميرا حاسوبك ككاميرا للجهاز."],
        ["الميكروفون", "ملف WAV يُشغَّل في ميكروفون الجهاز، للإدخال الصوتي والمكالمات."],
      ],
      more: ["مرجع سطر الأوامر (بالإنجليزية)", "/docs/cli/"],
      panels: { gps: "لوحة GPS في جذر: خريطة ومسار يعمل بسرعة 2×", network: "لوحة الشبكة في جذر: سرعات من الكاملة حتى GSM", sensors: "لوحة الحسّاسات في جذر: التدوير والحركة والإضاءة والحرارة" },
    },
    capture: {
      menu: "التنقيح",
      title: "اعرف ما حدث، ثم أعده",
      lead: "تعمل نافذة الجهاز بلوحة مفاتيحك وفأرتك، ومعها الأدوات التي تحتاجها حين يتعطل شيء.",
      items: [
        ["Logcat", "مباشرةً تحت الشاشة، مع تصفية بالمستوى وبالنص."],
        ["السحب والإفلات", "أفلت ملف APK لتثبيته، أو أي ملف لنسخه إلى الجهاز."],
        ["لقطات الشاشة والتسجيل", "صور PNG، وفيديو مع صوت الجهاز."],
        ["اللقطات", "احفظ حالة وعُد إليها. تتذكر كل لقطة وضع جذرها، فلا تُفسد الاستعادة جهازك."],
        ["وكيل HTTP", "وجّه الجهاز إلى Burp أو mitmproxy بخطوة واحدة."],
        ["مجلدات متزامنة", "أبقِ مجلدًا على حاسوبك منسوخًا إلى الجهاز وأنت تعمل عليه."],
      ],
      more: ["مرجع سطر الأوامر (بالإنجليزية)", "/docs/cli/"],
      imageAlt: "نافذة جهاز في جذر مع logcat مفتوحًا أسفل الشاشة ويعرض خطأً قاتلًا",
    },
    ios: {
      menu: "iOS",
      title: "محاكيات iOS مُخفَّفة",
      lead: "على ماك مع Xcode، تظهر محاكياتك إلى جانب أجهزة أندرويد، وتقبل النقرات والتثبيت ولقطات الشاشة نفسها.",
      items: [
        ["نحو 1 GB لكل منها", "يوقف التخفيف نحو 170 خدمة خلفية لا يحتاجها الاختبار، فيستهلك المحاكي نحو 1 GB بدل نحو 4. يتطلب iOS 18.5 أو أحدث."],
        ["محاكٍ لكل جلسة", "احجز محاكيًا جديدًا لاختبار أو لوكيل، ويُحذف حين ينتهي الحجز."],
        ["تحكّم من أي مكان", "انقر واسحب واكتب واقرأ شجرة الواجهة من التطبيق أو سطر الأوامر أو وكيل."],
      ],
      more: ["محاكيات iOS (بالإنجليزية)", "/docs/ios-simulators/"],
    },
    automate: {
      menu: "الأوامر والوكلاء",
      title: "كل زر هو أمر أيضًا",
      lead: "يتشارك التطبيق وسطر الأوامر وخادم MCP محركًا واحدًا، فكل ما تنقره يستطيع سكربت أو وكيل أن يفعله.",
      items: [
        ["جاهز لـ CI", "مخرجات JSON ورموز خروج ثابتة، دون حاجة إلى نافذة."],
        ["الوكلاء عبر MCP", "يستطيع Claude وغيره رؤية الشاشة والنقر والكتابة وقراءة شجرة الواجهة والسجل."],
        ["حدود واضحة", "لا يستطيع وكيل مسح جهاز لم ينشئه أو حذفه إلا إذا سمحت له."],
        ["أجهزة مؤقتة", "جهّز جهازًا واحدًا كأساس، ثم وزّع نسخًا تعمل في ثوانٍ وتختفي بعد الاستخدام."],
        ["أجهزة على حاسوب آخر (ميزة تجريبية)", "شغّل الأجهزة على ماك أو لينكس آخر واستخدمها من حاسوبك، عبر ssh أو TLS."],
        ["المهارات", "تعليمات جاهزة تعلّم Claude Code وCursor وCodex استخدام جذر."],
      ],
      more: ["وكلاء الذكاء الاصطناعي وMCP (بالإنجليزية)", "/docs/mcp/"],
      imageAlt: "مكتبة جذر مع أجهزة للوكلاء: نسختان محجوزتان من جهاز أساس، وميزانية ذاكرة تتسع لجهاز آخر",
    },
  },
  platforms: {
    menu: "الأنظمة",
    title: "ماك ولينكس وويندوز جنبًا إلى جنب",
    head: ["", "ماك", "لينكس", "ويندوز"],
    rows: [
      ["المتطلبات", "macOS 14 أو أحدث، Apple Silicon", "x86_64 وKVM وglibc 2.35 أو أحدث", "ويندوز 11 على x64 مع Windows Hypervisor Platform"],
      ["يأتي بصيغة", "DMG وHomebrew", "AppImage و‎.deb وأرشيف tar", "MSI وwinget وzip (سطر الأوامر فقط)"],
      ["التطبيق وسطر الأوامر وMCP", "نعم", "نعم", "نعم"],
      ["جذر Shell وجذر كامل", "نعم", "نعم", "نعم"],
      ["صور أندرويد", "arm64", "x86_64", "x86_64"],
      ["تسجيل شاشة الجهاز", "MP4", "WebM حتى 3 دقائق", "WebM حتى 3 دقائق"],
      ["محاكيات iOS", "نعم، مع Xcode", "لا", "لا"],
    ],
    note: "يتحدث التطبيق English والعربية وEspañol و简体中文 وPortuguês (Brasil).",
    get: "نزّل جذر",
    compare: "قارن مع Genymotion (بالإنجليزية)",
  },
};

export const features: Record<Locale, Features> = { en, ar };
