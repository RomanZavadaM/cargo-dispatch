#![forbid(unsafe_code)]

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Path, Request, State},
    http::{
        HeaderMap, HeaderValue, StatusCode, Uri,
        header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE},
    },
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use cargo_dispatch_contracts::{
    TripNavigationTarget, TripPlanningBasis, TripPointKind, TripRoadGeometry,
    TripRoadGeometryPoint, TripRoutePoint, TripRoutingIdentity,
};
use cargo_dispatch_domain::{DocumentId, PointId};
use cargo_dispatch_geo::{
    GeoPoint, NormalizedStatus, RouteRequest, VehicleRoutingProfile,
    valhalla_http::{ValhallaHttpClient, ValhallaHttpError, ValhallaRuntimeConfig},
};
use cargo_dispatch_trip_files::{
    ActiveTripSessionMetadata, DispatchFigures, DocumentDirection, DocumentStoreDraft,
    DriverLocationSample, StoredDocument, TripFolder, UploadDescriptor, UploadProgress,
};
use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    path::{Path as FsPath, PathBuf},
    sync::{Arc, Mutex, RwLock},
};
use tempfile::NamedTempFile;
use tokio::{
    fs::File as TokioFile,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    net::TcpListener,
    sync::oneshot,
    task::JoinHandle,
};

const MAX_UPLOAD_BYTES: u64 = 512 * 1024 * 1024;
/// The largest part of a file accepted or sent in one request.
const MAX_PART_BYTES: u64 = 8 * 1024 * 1024;
const STREAM_CHUNK_BYTES: usize = 64 * 1024;

const DRIVER_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="referrer" content="strict-origin-when-cross-origin">
<title>Cargo Dispatch — Trip</title>
<style>
:root{font-family:system-ui,sans-serif;color:#202124;background:#f6f7f8}
*{box-sizing:border-box}
body{margin:0;background:#f6f7f8;color:#202124;overflow-x:hidden}
main{width:min(100%,1440px);margin:auto;padding:20px;display:grid;grid-template-columns:minmax(0,2fr) minmax(320px,1fr);grid-template-areas:"title title" "status status" "map files" "route files" "route location";gap:14px;align-items:start}
h1{margin:0}.title-row{grid-area:title;display:flex;gap:12px;align-items:center;justify-content:space-between;flex-wrap:wrap}.language-picker{display:flex;gap:8px;align-items:center}.language-picker select{width:auto;min-width:180px}
#status{grid-area:status;margin:0;padding:10px 12px;border-radius:10px;background:#eef3f8}
section{background:white;border:1px solid #ddd;border-radius:12px;padding:16px;min-width:0}
#mapSection{grid-area:map}
#routeSection{grid-area:route}
#filesSection{grid-area:files}
#locationSection{grid-area:location}
.trip-map{position:relative;height:420px;overflow:hidden;border:1px solid #c8d0d8;border-radius:10px;background:#e7ecef;touch-action:none}
.map-tiles,.map-overlays{position:absolute;inset:0;overflow:hidden}
.map-tiles img{position:absolute;width:256px;height:256px;max-width:none;user-select:none;pointer-events:none}
.map-overlays{pointer-events:none;z-index:2}
.map-marker{position:absolute;transform:translate(-50%,-50%);display:grid;place-items:center;width:30px;height:30px;border:2px solid #fff;border-radius:999px;background:#1769aa;color:#fff;font-size:12px;font-weight:700;box-shadow:0 1px 5px #0006}
.map-marker.completed{background:#68727d}
.map-location-marker{width:18px;height:18px;background:#d63b2f;border-width:3px;box-shadow:0 0 0 5px #d63b2f33}
.map-controls{position:absolute;top:10px;right:10px;z-index:4;display:flex;gap:6px}
.map-controls button{min-width:42px;background:#fff}
.map-attribution{position:absolute;right:4px;bottom:3px;z-index:4;padding:2px 5px;border-radius:4px;background:#ffffffe6;color:#345;font-size:11px;text-decoration:none}
.map-note{margin-bottom:0;color:#5f6670;font-size:13px}
button,input,select{font:inherit;max-width:100%}
button{min-height:40px;padding:8px 12px;border:1px solid #b8bec6;border-radius:8px;background:#fff;cursor:pointer}
button:disabled{cursor:default;opacity:.55}
input[type=file],select{width:100%;min-width:0}
label{display:grid;gap:6px;margin:10px 0}
.file-picker{flex:1 1 220px;margin:0}
.file-picker span{font-weight:600}
.row{display:flex;gap:8px;align-items:center;flex-wrap:wrap}
.point{padding:12px 0;border-bottom:1px solid #eee;min-width:0}
.point:last-child{border-bottom:0}
.point-header{display:flex;gap:10px;align-items:flex-start;justify-content:space-between;flex-wrap:wrap}
.point-title{font-weight:650;overflow-wrap:anywhere}
.point-actions{display:flex;gap:6px;flex-wrap:wrap}
.point-nav{margin-top:8px;color:#4f5660;overflow-wrap:anywhere}
.point-nav a{display:inline-block;margin-left:4px}
#documents ul{padding-left:20px;margin-bottom:0}
#documents li{overflow-wrap:anywhere;margin:6px 0}
small{color:#666}.error{color:#a40000}.ok{color:#176b2c}
@media (min-width:700px) and (max-width:1099px){
  main{grid-template-columns:minmax(0,1fr) minmax(0,1fr);grid-template-areas:"title title" "status status" "map map" "route route" "files location";padding:18px}
  .trip-map{height:360px}
}
@media (max-width:699px){
  main{display:block;width:100%;padding:12px}
  h1{font-size:1.55rem}
  #status{margin:10px 0}
  section{margin:10px 0;padding:13px}
  .row{align-items:stretch}
  .row>button,.row>input{width:100%}
  .point-header{display:block}
  .point-actions{margin-top:8px}
  .point-actions button{flex:1 1 72px}
  .trip-map{height:300px}
}
</style>
</head>
<body>
<main>
<div class="title-row">
<h1 id="appTitle">Cargo Dispatch — Trip</h1>
<label class="language-picker"><span id="languageLabel">Language</span>
<select id="languageSelect"></select>
</label>
</div>
<p id="status">Loading…</p>

<section id="mapSection">
<h2 id="mapTitle">Map</h2>
<div id="tripMap" class="trip-map" aria-label="Trip map">
  <div class="map-tiles" aria-hidden="true"></div>
  <div class="map-overlays" aria-hidden="true"></div>
  <div class="map-controls">
    <button id="mapZoomIn" type="button" aria-label="Zoom in">+</button>
    <button id="mapZoomOut" type="button" aria-label="Zoom out">−</button>
    <button id="mapFit" type="button">Trip</button>
  </div>
  <a class="map-attribution" href="https://www.openstreetmap.org/copyright" target="_blank" rel="noopener">© OpenStreetMap contributors</a>
</div>
<p id="mapNote" class="map-note"></p>
</section>

<section id="routeSection">
<h2 id="routeTitle">Route</h2>
<div id="points"></div>
</section>

<section id="filesSection">
<h2 id="filesTitle">Documents / photos / video</h2>
<div id="documents"></div>
<label><span id="attachPointLabel">Attach to point</span>
<select id="filePoint"><option value="">Whole trip</option></select>
</label>
<div class="row">
<label class="file-picker"><span id="fileLabel">File</span>
<input id="file" type="file" multiple accept="image/*,video/*,application/pdf,*/*">
</label>
<label class="file-picker"><span id="cameraLabel">Photo / video</span>
<input id="camera" type="file" accept="image/*,video/*" capture="environment">
</label>
<button id="sendFile" type="button">Send to Control</button>
</div>
<p id="fileStatus"></p>
</section>

<section id="locationSection">
<h2 id="locationTitle">Location</h2>
<p id="location">Not sent yet</p>
<div class="row">
<button id="startLocation" type="button">Start location sharing</button>
<button id="stopLocation" type="button" disabled>Stop</button>
</div>
<p id="locationStatus"></p>
</section>
</main>
<script>
const LANGUAGES = [
  ["uk", "🇺🇦 Українська"],
  ["en", "🇬🇧 English"],
  ["de", "🇩🇪 Deutsch"],
  ["fr", "🇫🇷 Français"],
  ["es", "🇪🇸 Español"],
  ["ko", "🇰🇷 한국어"],
  ["ja", "🇯🇵 日本語"],
  ["zh-Hans", "🇨🇳 简体中文"]
];

const I18N = {
  uk: {
    title:"Cargo Dispatch — рейс",
    language:"Мова",
    loading:"Завантаження…",
    map:"Карта",
    tripMap:"Карта рейсу",
    zoomIn:"Збільшити карту",
    zoomOut:"Зменшити карту",
    fit:"Рейс",
    mapNote:"Точки рейсу та остання передана позиція. Лінія дороги з’являється, коли диспетчер її порахував.",
    route:"Маршрут",
    files:"Документи / фото / відео",
    attach:"Прив'язати до точки",
    wholeTrip:"Рейс у цілому",
    file:"Файл",
    camera:"Фото / відео",
    sendControl:"Надіслати диспетчеру",
    location:"Геолокація",
    noLocation:"Ще не передавалась",
    startLocation:"Почати передачу геолокації",
    stop:"Зупинити",
    latestPosition:"Остання позиція водія",
    completed:"виконано",
    open:"відкрито",
    complete:"Позначити виконаною",
    moveUp:"Перемістити точку вище",
    moveDown:"Перемістити точку нижче",
    openNavigation:"Відкрити навігацію",
    noDocuments:"Документів ще немає",
    fromOperator:"від диспетчера",
    fromDriver:"від водія",
    chooseMedia:"Спочатку виберіть файл або фото/відео",
    transferring:"Передача…",
    fileAccepted:"Диспетчер отримав файл",
    transferFailed:"Передача не вдалася",
    retrySameId:"Надішліть той самий файл ще раз — він не задвоїться.",
    geoUnsupported:"Браузер не підтримує геолокацію",
    geoHttps:"Браузер телефона передає позицію лише через захищене з’єднання (HTTPS). Маршрут і файли працюють і без нього.",
    positionAccepted:"Диспетчер отримав позицію",
    positionRejected:"Позицію не передано",
    geoUnavailable:"Позицію визначити не вдалося. Перевірте дозвіл на геолокацію.",
    connected:"Підключено до диспетчера",
    confirmDone:"Точку виконано? Скасувати цю позначку не можна.",
    unitB:"Б",
    unitKB:"КБ",
    unitMB:"МБ",
    problemNoConnection:"Немає зв’язку з диспетчером. Перевірте мережу.",
    problemExpired:"Посилання не діє. Попросіть у диспетчера нове.",
    problemRouteChanged:"Рейс щойно змінився. Дані оновлено, перевірте й повторіть.",
    problemTooLarge:"Файл завеликий.",
    problemRefused:"Не вдалося виконати дію. Спробуйте ще раз."
  },
  en: {
    title:"Cargo Dispatch — Trip",
    language:"Language",
    loading:"Loading…",
    map:"Map",
    tripMap:"Trip map",
    zoomIn:"Zoom in",
    zoomOut:"Zoom out",
    fit:"Trip",
    mapNote:"Trip stops and the last sent position. The road line appears once the dispatcher has calculated it.",
    route:"Route",
    files:"Documents / photos / video",
    attach:"Attach to point",
    wholeTrip:"Whole trip",
    file:"File",
    camera:"Photo / video",
    sendControl:"Send to dispatcher",
    location:"Location",
    noLocation:"Not sent yet",
    startLocation:"Start location sharing",
    stop:"Stop",
    latestPosition:"Latest driver position",
    completed:"completed",
    open:"open",
    complete:"Mark as done",
    moveUp:"Move point up",
    moveDown:"Move point down",
    openNavigation:"Open navigation",
    noDocuments:"No documents yet",
    fromOperator:"from the dispatcher",
    fromDriver:"from the driver",
    chooseMedia:"Choose a file or photo/video first",
    transferring:"Sending…",
    fileAccepted:"The dispatcher received the file",
    transferFailed:"Transfer failed",
    retrySameId:"Send the same file again; it will not be duplicated.",
    geoUnsupported:"This browser does not support geolocation",
    geoHttps:"A phone browser shares the position only over a secure (HTTPS) connection. Route and files work without it.",
    positionAccepted:"The dispatcher received the position",
    positionRejected:"The position was not sent",
    geoUnavailable:"The position could not be determined. Check the location permission.",
    connected:"Connected to the dispatcher",
    confirmDone:"Stop done? This mark cannot be undone.",
    unitB:"B",
    unitKB:"KB",
    unitMB:"MB",
    problemNoConnection:"No connection to the dispatcher. Check the network.",
    problemExpired:"The link no longer works. Ask the dispatcher for a new one.",
    problemRouteChanged:"The trip has just changed. It was refreshed; check and try again.",
    problemTooLarge:"The file is too large.",
    problemRefused:"The action failed. Try again."
  },
  de: {
    title:"Cargo Dispatch — Tour",
    language:"Sprache",
    loading:"Laden…",
    map:"Karte",
    tripMap:"Tourkarte",
    zoomIn:"Vergrößern",
    zoomOut:"Verkleinern",
    fit:"Tour",
    mapNote:"Tourpunkte und zuletzt gesendete Position. Die Straßenlinie erscheint, sobald der Disponent sie berechnet hat.",
    route:"Route",
    files:"Dokumente / Fotos / Videos",
    attach:"An Punkt anhängen",
    wholeTrip:"Gesamte Tour",
    file:"Datei",
    camera:"Foto / Video",
    sendControl:"An Disponenten senden",
    location:"Standort",
    noLocation:"Noch nicht gesendet",
    startLocation:"Standortübertragung starten",
    stop:"Stoppen",
    latestPosition:"Letzte Fahrerposition",
    completed:"erledigt",
    open:"offen",
    complete:"Als erledigt markieren",
    moveUp:"Punkt nach oben",
    moveDown:"Punkt nach unten",
    openNavigation:"Navigation öffnen",
    noDocuments:"Noch keine Dokumente",
    fromOperator:"vom Disponenten",
    fromDriver:"vom Fahrer",
    chooseMedia:"Zuerst Datei oder Foto/Video wählen",
    transferring:"Übertragung…",
    fileAccepted:"Der Disponent hat die Datei erhalten",
    transferFailed:"Übertragung fehlgeschlagen",
    retrySameId:"Dieselbe Datei erneut senden – sie wird nicht doppelt angelegt.",
    geoUnsupported:"Browser unterstützt keine Geolokalisierung",
    geoHttps:"Der Telefonbrowser überträgt die Position nur über eine sichere Verbindung (HTTPS). Route und Dateien funktionieren auch ohne.",
    positionAccepted:"Der Disponent hat die Position erhalten",
    positionRejected:"Position nicht gesendet",
    geoUnavailable:"Position nicht bestimmbar. Standortberechtigung prüfen.",
    connected:"Mit dem Disponenten verbunden",
    confirmDone:"Punkt erledigt? Diese Markierung lässt sich nicht zurücknehmen.",
    unitB:"B",
    unitKB:"KB",
    unitMB:"MB",
    problemNoConnection:"Keine Verbindung zum Disponenten. Netzwerk prüfen.",
    problemExpired:"Der Link gilt nicht mehr. Bitten Sie um einen neuen.",
    problemRouteChanged:"Die Tour wurde gerade geändert. Aktualisiert; bitte prüfen und wiederholen.",
    problemTooLarge:"Die Datei ist zu groß.",
    problemRefused:"Aktion fehlgeschlagen. Bitte erneut versuchen."
  },
  fr: {
    title:"Cargo Dispatch — Trajet",
    language:"Langue",
    loading:"Chargement…",
    map:"Carte",
    tripMap:"Carte du trajet",
    zoomIn:"Zoom avant",
    zoomOut:"Zoom arrière",
    fit:"Trajet",
    mapNote:"Points du trajet et dernière position envoyée. Le tracé routier apparaît une fois calculé par le régulateur.",
    route:"Itinéraire",
    files:"Documents / photos / vidéos",
    attach:"Associer au point",
    wholeTrip:"Trajet entier",
    file:"Fichier",
    camera:"Photo / vidéo",
    sendControl:"Envoyer au régulateur",
    location:"Géolocalisation",
    noLocation:"Pas encore transmise",
    startLocation:"Démarrer la géolocalisation",
    stop:"Arrêter",
    latestPosition:"Dernière position du conducteur",
    completed:"terminé",
    open:"ouvert",
    complete:"Marquer comme fait",
    moveUp:"Monter le point",
    moveDown:"Descendre le point",
    openNavigation:"Ouvrir la navigation",
    noDocuments:"Aucun document",
    fromOperator:"du régulateur",
    fromDriver:"du conducteur",
    chooseMedia:"Choisissez d’abord un fichier ou une photo/vidéo",
    transferring:"Envoi…",
    fileAccepted:"Le régulateur a reçu le fichier",
    transferFailed:"Échec du transfert",
    retrySameId:"Renvoyez le même fichier : il ne sera pas dupliqué.",
    geoUnsupported:"Ce navigateur ne prend pas en charge la géolocalisation",
    geoHttps:"Le navigateur du téléphone ne transmet la position qu’en connexion sécurisée (HTTPS). L’itinéraire et les fichiers fonctionnent sans.",
    positionAccepted:"Le régulateur a reçu la position",
    positionRejected:"Position non envoyée",
    geoUnavailable:"Position introuvable. Vérifiez l’autorisation de localisation.",
    connected:"Connecté au régulateur",
    confirmDone:"Point effectué ? Cette validation ne peut pas être annulée.",
    unitB:"o",
    unitKB:"Ko",
    unitMB:"Mo",
    problemNoConnection:"Pas de liaison avec le régulateur. Vérifiez le réseau.",
    problemExpired:"Le lien n’est plus valable. Demandez-en un nouveau.",
    problemRouteChanged:"Le trajet vient de changer. Il est actualisé ; vérifiez et recommencez.",
    problemTooLarge:"Le fichier est trop volumineux.",
    problemRefused:"L’action a échoué. Réessayez."
  },
  es: {
    title:"Cargo Dispatch — Viaje",
    language:"Idioma",
    loading:"Cargando…",
    map:"Mapa",
    tripMap:"Mapa del viaje",
    zoomIn:"Acercar",
    zoomOut:"Alejar",
    fit:"Viaje",
    mapNote:"Puntos del viaje y última posición enviada. La línea de carretera aparece cuando el despachador la calcula.",
    route:"Ruta",
    files:"Documentos / fotos / vídeo",
    attach:"Adjuntar al punto",
    wholeTrip:"Viaje completo",
    file:"Archivo",
    camera:"Foto / vídeo",
    sendControl:"Enviar al despachador",
    location:"Geolocalización",
    noLocation:"Aún no enviada",
    startLocation:"Iniciar geolocalización",
    stop:"Detener",
    latestPosition:"Última posición del conductor",
    completed:"completado",
    open:"abierto",
    complete:"Marcar como hecho",
    moveUp:"Mover punto arriba",
    moveDown:"Mover punto abajo",
    openNavigation:"Abrir navegación",
    noDocuments:"Aún no hay documentos",
    fromOperator:"del despachador",
    fromDriver:"del conductor",
    chooseMedia:"Elija primero un archivo o foto/vídeo",
    transferring:"Enviando…",
    fileAccepted:"El despachador ha recibido el archivo",
    transferFailed:"Falló la transferencia",
    retrySameId:"Envíe de nuevo el mismo archivo: no se duplicará.",
    geoUnsupported:"El navegador no admite geolocalización",
    geoHttps:"El navegador del teléfono solo envía la posición con conexión segura (HTTPS). La ruta y los archivos funcionan sin ella.",
    positionAccepted:"El despachador ha recibido la posición",
    positionRejected:"No se ha enviado la posición",
    geoUnavailable:"No se pudo obtener la posición. Revise el permiso de ubicación.",
    connected:"Conectado con el despachador",
    confirmDone:"¿Punto hecho? Esta marca no se puede deshacer.",
    unitB:"B",
    unitKB:"KB",
    unitMB:"MB",
    problemNoConnection:"Sin conexión con el despachador. Revise la red.",
    problemExpired:"El enlace ya no funciona. Pida uno nuevo.",
    problemRouteChanged:"El viaje acaba de cambiar. Se ha actualizado; revise y repita.",
    problemTooLarge:"El archivo es demasiado grande.",
    problemRefused:"No se pudo completar la acción. Inténtelo de nuevo."
  },
  ko: {
    title:"Cargo Dispatch — 운행",
    language:"언어",
    loading:"불러오는 중…",
    map:"지도",
    tripMap:"운행 지도",
    zoomIn:"확대",
    zoomOut:"축소",
    fit:"운행",
    mapNote:"운행 지점과 마지막으로 보낸 위치입니다. 도로선은 배차 담당자가 계산하면 표시됩니다.",
    route:"경로",
    files:"문서 / 사진 / 동영상",
    attach:"지점에 연결",
    wholeTrip:"전체 운행",
    file:"파일",
    camera:"사진 / 동영상",
    sendControl:"배차 담당자에게 보내기",
    location:"위치",
    noLocation:"아직 전송되지 않음",
    startLocation:"위치 전송 시작",
    stop:"중지",
    latestPosition:"마지막 운전자 위치",
    completed:"완료",
    open:"열림",
    complete:"완료로 표시",
    moveUp:"지점 위로",
    moveDown:"지점 아래로",
    openNavigation:"내비게이션 열기",
    noDocuments:"아직 문서가 없습니다",
    fromOperator:"배차 담당자가 보냄",
    fromDriver:"운전자가 보냄",
    chooseMedia:"먼저 파일 또는 사진/동영상을 선택하세요",
    transferring:"전송 중…",
    fileAccepted:"배차 담당자가 파일을 받았습니다",
    transferFailed:"전송 실패",
    retrySameId:"같은 파일을 다시 보내도 중복되지 않습니다.",
    geoUnsupported:"브라우저가 위치 기능을 지원하지 않습니다",
    geoHttps:"휴대전화 브라우저는 보안 연결(HTTPS)에서만 위치를 보냅니다. 경로와 파일은 없어도 작동합니다.",
    positionAccepted:"배차 담당자가 위치를 받았습니다",
    positionRejected:"위치를 보내지 못했습니다",
    geoUnavailable:"위치를 확인할 수 없습니다. 위치 권한을 확인하세요.",
    connected:"배차 담당자와 연결됨",
    confirmDone:"지점을 완료했습니까? 이 표시는 취소할 수 없습니다.",
    unitB:"B",
    unitKB:"KB",
    unitMB:"MB",
    problemNoConnection:"배차 담당자와 연결되지 않습니다. 네트워크를 확인하세요.",
    problemExpired:"링크가 더 이상 유효하지 않습니다. 새 링크를 요청하세요.",
    problemRouteChanged:"운행이 방금 변경되었습니다. 새로 불러왔으니 확인 후 다시 시도하세요.",
    problemTooLarge:"파일이 너무 큽니다.",
    problemRefused:"작업에 실패했습니다. 다시 시도하세요."
  },
  ja: {
    title:"Cargo Dispatch — 運行",
    language:"言語",
    loading:"読み込み中…",
    map:"地図",
    tripMap:"運行マップ",
    zoomIn:"拡大",
    zoomOut:"縮小",
    fit:"運行",
    mapNote:"運行の地点と最後に送信した位置です。道路線は配車担当が計算すると表示されます。",
    route:"ルート",
    files:"文書 / 写真 / 動画",
    attach:"地点に関連付け",
    wholeTrip:"運行全体",
    file:"ファイル",
    camera:"写真 / 動画",
    sendControl:"配車担当に送る",
    location:"位置情報",
    noLocation:"まだ送信されていません",
    startLocation:"位置送信を開始",
    stop:"停止",
    latestPosition:"最新のドライバー位置",
    completed:"完了",
    open:"未完了",
    complete:"完了にする",
    moveUp:"地点を上へ",
    moveDown:"地点を下へ",
    openNavigation:"ナビを開く",
    noDocuments:"文書はまだありません",
    fromOperator:"配車担当から",
    fromDriver:"ドライバーから",
    chooseMedia:"先にファイルまたは写真/動画を選択してください",
    transferring:"送信中…",
    fileAccepted:"配車担当がファイルを受け取りました",
    transferFailed:"送信に失敗しました",
    retrySameId:"同じファイルを再送しても重複しません。",
    geoUnsupported:"ブラウザは位置情報に対応していません",
    geoHttps:"スマートフォンのブラウザーは安全な接続（HTTPS）でのみ位置を送信します。経路とファイルはなくても使えます。",
    positionAccepted:"配車担当が位置を受け取りました",
    positionRejected:"位置を送信できませんでした",
    geoUnavailable:"位置を取得できません。位置情報の許可を確認してください。",
    connected:"配車担当に接続中",
    confirmDone:"地点は完了しましたか？この記録は取り消せません。",
    unitB:"B",
    unitKB:"KB",
    unitMB:"MB",
    problemNoConnection:"配車担当に接続できません。ネットワークを確認してください。",
    problemExpired:"リンクは無効です。新しいリンクを依頼してください。",
    problemRouteChanged:"運行が変更されました。更新したので確認してやり直してください。",
    problemTooLarge:"ファイルが大きすぎます。",
    problemRefused:"操作に失敗しました。もう一度お試しください。"
  },
  "zh-Hans": {
    title:"Cargo Dispatch — 行程",
    language:"语言",
    loading:"正在加载…",
    map:"地图",
    tripMap:"行程地图",
    zoomIn:"放大",
    zoomOut:"缩小",
    fit:"行程",
    mapNote:"显示行程地点和最近发送的位置。调度员计算后显示道路线。",
    route:"路线",
    files:"文档 / 照片 / 视频",
    attach:"关联到站点",
    wholeTrip:"整个行程",
    file:"文件",
    camera:"照片 / 视频",
    sendControl:"发送给调度员",
    location:"位置",
    noLocation:"尚未发送",
    startLocation:"开始发送位置",
    stop:"停止",
    latestPosition:"最近司机位置",
    completed:"已完成",
    open:"未完成",
    complete:"标记完成",
    moveUp:"上移站点",
    moveDown:"下移站点",
    openNavigation:"打开导航",
    noDocuments:"尚无文档",
    fromOperator:"调度员发送",
    fromDriver:"司机发送",
    chooseMedia:"请先选择文件或照片/视频",
    transferring:"正在发送…",
    fileAccepted:"调度员已收到文件",
    transferFailed:"传输失败",
    retrySameId:"重新发送同一文件不会重复保存。",
    geoUnsupported:"浏览器不支持地理位置",
    geoHttps:"手机浏览器仅在安全连接（HTTPS）下发送位置。路线和文件不受影响。",
    positionAccepted:"调度员已收到位置",
    positionRejected:"位置未发送",
    geoUnavailable:"无法确定位置，请检查定位权限。",
    connected:"已连接调度员",
    confirmDone:"该地点已完成？此标记无法撤销。",
    unitB:"B",
    unitKB:"KB",
    unitMB:"MB",
    problemNoConnection:"无法连接调度员，请检查网络。",
    problemExpired:"链接已失效，请向调度员索取新链接。",
    problemRouteChanged:"行程刚刚变更，已刷新，请核对后重试。",
    problemTooLarge:"文件过大。",
    problemRefused:"操作失败，请重试。"
  }
};

function normalizeLanguage(value) {
  const lower = (value || "").toLowerCase();
  if (lower.startsWith("uk")) return "uk";
  if (lower.startsWith("de")) return "de";
  if (lower.startsWith("fr")) return "fr";
  if (lower.startsWith("es")) return "es";
  if (lower.startsWith("ko")) return "ko";
  if (lower.startsWith("ja")) return "ja";
  if (lower.startsWith("zh")) return "zh-Hans";
  return "en";
}

let uiLanguage = normalizeLanguage(localStorage.getItem("cargo-dispatch-driver-locale") || navigator.language);
function t(key) { return I18N[uiLanguage][key] || I18N.en[key] || key; }

function applyLanguage() {
  document.documentElement.lang = uiLanguage;
  document.title = t("title");
  document.getElementById("appTitle").textContent = t("title");
  document.getElementById("languageLabel").textContent = t("language");
  document.getElementById("mapTitle").textContent = t("map");
  document.getElementById("tripMap").setAttribute("aria-label", t("tripMap"));
  document.getElementById("mapZoomIn").setAttribute("aria-label", t("zoomIn"));
  document.getElementById("mapZoomOut").setAttribute("aria-label", t("zoomOut"));
  document.getElementById("mapFit").textContent = t("fit");
  document.getElementById("mapNote").textContent = t("mapNote");
  document.getElementById("routeTitle").textContent = t("route");
  document.getElementById("filesTitle").textContent = t("files");
  document.getElementById("attachPointLabel").textContent = t("attach");
  document.getElementById("fileLabel").textContent = t("file");
  document.getElementById("cameraLabel").textContent = t("camera");
  document.getElementById("sendFile").textContent = t("sendControl");
  document.getElementById("locationTitle").textContent = t("location");
  document.getElementById("startLocation").textContent = t("startLocation");
  document.getElementById("stopLocation").textContent = t("stop");
  if (!currentTrip) {
    document.getElementById("status").textContent = t("loading");
    document.getElementById("location").textContent = t("noLocation");
    return;
  }
  renderRoute();
  renderDocuments();
  renderLocation();
  renderTripMap();
}

const languageSelect = document.getElementById("languageSelect");
for (const [code, label] of LANGUAGES) {
  const option = document.createElement("option");
  option.value = code;
  option.textContent = label;
  languageSelect.append(option);
}
languageSelect.value = uiLanguage;
languageSelect.addEventListener("change", () => {
  uiLanguage = normalizeLanguage(languageSelect.value);
  localStorage.setItem("cargo-dispatch-driver-locale", uiLanguage);
  applyLanguage();
});

const token = decodeURIComponent(location.pathname.split("/").pop());
let currentTrip = null;
let watchId = null;
let lastLocationSentAt = 0;

const tripMapState = {
  zoom: 6,
  centerLat: 49.0,
  centerLon: 31.0,
  initialized: false,
  dragging: false,
  dragStartX: 0,
  dragStartY: 0,
  dragCenterX: 0,
  dragCenterY: 0,
  dataSignature: ""
};

function mapClampLat(latitude) {
  return Math.max(-85.05112878, Math.min(85.05112878, latitude));
}

function mapWorldSize(zoom) {
  return 256 * Math.pow(2, zoom);
}

function mapProject(latitude, longitude, zoom) {
  const size = mapWorldSize(zoom);
  const lat = mapClampLat(latitude) * Math.PI / 180;
  const sin = Math.sin(lat);
  return {
    x: (longitude + 180) / 360 * size,
    y: (0.5 - Math.log((1 + sin) / (1 - sin)) / (4 * Math.PI)) * size
  };
}

function mapUnproject(x, y, zoom) {
  const size = mapWorldSize(zoom);
  const longitude = x / size * 360 - 180;
  const mercator = Math.PI * (1 - 2 * y / size);
  const latitude = Math.atan(Math.sinh(mercator)) * 180 / Math.PI;
  return {latitude: mapClampLat(latitude), longitude};
}

function tripMapMarkerCoordinates() {
  if (!currentTrip) return [];
  const coordinates = [];
  for (const point of currentTrip.points) {
    if (point.navigation) {
      coordinates.push({
        latitude: point.navigation.latitude,
        longitude: point.navigation.longitude,
        type: "point",
        sequence: point.sequence,
        title: point.title,
        completed: point.completed
      });
    }
  }
  if (currentTrip.latest_location) {
    coordinates.push({
      latitude: currentTrip.latest_location.latitude,
      longitude: currentTrip.latest_location.longitude,
      type: "location",
      title: t("latestPosition")
    });
  }
  return coordinates;
}

function tripMapExtentCoordinates() {
  const coordinates = tripMapMarkerCoordinates().map(item => ({
    latitude: item.latitude,
    longitude: item.longitude
  }));
  if (currentTrip && currentTrip.road_geometry) {
    for (const point of currentTrip.road_geometry.points) {
      coordinates.push({
        latitude: point.latitude,
        longitude: point.longitude
      });
    }
  }
  return coordinates;
}

function renderTripMap() {
  const host = document.getElementById("tripMap");
  if (!host) return;
  const width = Math.max(1, host.clientWidth);
  const height = Math.max(1, host.clientHeight);
  const zoom = tripMapState.zoom;
  const center = mapProject(tripMapState.centerLat, tripMapState.centerLon, zoom);
  const left = center.x - width / 2;
  const top = center.y - height / 2;
  const tileLayer = host.querySelector(".map-tiles");
  const overlayLayer = host.querySelector(".map-overlays");
  tileLayer.replaceChildren();
  overlayLayer.replaceChildren();

  const tileMinX = Math.floor(left / 256) - 1;
  const tileMaxX = Math.floor((left + width) / 256) + 1;
  const tileMinY = Math.floor(top / 256) - 1;
  const tileMaxY = Math.floor((top + height) / 256) + 1;
  const tileCount = Math.pow(2, zoom);
  for (let tileX = tileMinX; tileX <= tileMaxX; tileX++) {
    const wrappedX = ((tileX % tileCount) + tileCount) % tileCount;
    for (let tileY = tileMinY; tileY <= tileMaxY; tileY++) {
      if (tileY < 0 || tileY >= tileCount) continue;
      const image = document.createElement("img");
      image.alt = "";
      image.draggable = false;
      image.loading = "lazy";
      image.src = "https://tile.openstreetmap.org/" + zoom + "/" + wrappedX + "/" + tileY + ".png";
      image.style.left = (tileX * 256 - left) + "px";
      image.style.top = (tileY * 256 - top) + "px";
      image.addEventListener("error", () => image.remove());
      tileLayer.append(image);
    }
  }

  if (currentTrip && currentTrip.road_geometry && currentTrip.road_geometry.points.length >= 2) {
    const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    svg.setAttribute("viewBox", "0 0 " + width + " " + height);
    svg.setAttribute("width", String(width));
    svg.setAttribute("height", String(height));
    svg.style.position = "absolute";
    svg.style.inset = "0";
    const polyline = document.createElementNS("http://www.w3.org/2000/svg", "polyline");
    const shownPoints = currentTrip.road_geometry.points.map(point => {
      const projected = mapProject(point.latitude, point.longitude, zoom);
      return (projected.x - left) + "," + (projected.y - top);
    });
    polyline.setAttribute("points", shownPoints.join(" "));
    polyline.setAttribute("fill", "none");
    polyline.setAttribute("stroke", "rgb(23, 105, 170)");
    polyline.setAttribute("stroke-width", "5");
    polyline.setAttribute("stroke-linecap", "round");
    polyline.setAttribute("stroke-linejoin", "round");
    svg.append(polyline);
    overlayLayer.append(svg);
  }

  for (const item of tripMapMarkerCoordinates()) {
    const projected = mapProject(item.latitude, item.longitude, zoom);
    const marker = document.createElement("div");
    marker.className = item.type === "location"
      ? "map-marker map-location-marker"
      : "map-marker" + (item.completed ? " completed" : "");
    marker.style.left = (projected.x - left) + "px";
    marker.style.top = (projected.y - top) + "px";
    marker.title = item.title;
    marker.textContent = item.type === "location" ? "" : String(item.sequence);
    overlayLayer.append(marker);
  }
}

function fitTripMap() {
  const host = document.getElementById("tripMap");
  const coordinates = tripMapExtentCoordinates();
  if (!host || !coordinates.length) {
    tripMapState.initialized = true;
    renderTripMap();
    return;
  }
  const width = Math.max(1, host.clientWidth - 72);
  const height = Math.max(1, host.clientHeight - 72);
  let chosenZoom = 3;
  let center = {latitude: coordinates[0].latitude, longitude: coordinates[0].longitude};
  for (let zoom = 18; zoom >= 3; zoom--) {
    const projected = coordinates.map(item => mapProject(item.latitude, item.longitude, zoom));
    const xs = projected.map(item => item.x);
    const ys = projected.map(item => item.y);
    const minX = Math.min(...xs);
    const maxX = Math.max(...xs);
    const minY = Math.min(...ys);
    const maxY = Math.max(...ys);
    if (maxX - minX <= width && maxY - minY <= height) {
      chosenZoom = zoom;
      center = mapUnproject((minX + maxX) / 2, (minY + maxY) / 2, zoom);
      break;
    }
  }
  tripMapState.zoom = chosenZoom;
  tripMapState.centerLat = center.latitude;
  tripMapState.centerLon = center.longitude;
  tripMapState.initialized = true;
  renderTripMap();
}

function updateTripMap() {
  const signature = JSON.stringify({
    markers: tripMapMarkerCoordinates(),
    roadGeometry: currentTrip ? currentTrip.road_geometry : null
  });
  if (tripMapState.initialized && signature === tripMapState.dataSignature) return;
  tripMapState.dataSignature = signature;
  if (!tripMapState.initialized) {
    fitTripMap();
  } else {
    renderTripMap();
  }
}

function changeTripMapZoom(delta) {
  tripMapState.zoom = Math.max(3, Math.min(18, tripMapState.zoom + delta));
  renderTripMap();
}

function endpoint(path) {
  return "/api/trip/" + encodeURIComponent(token) + path;
}

function newDocumentId() {
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  if (bytes.every(value => value === 0)) bytes[0] = 1;
  return Array.from(bytes, value => value.toString(16).padStart(2, "0")).join("");
}

async function api(path, options) {
  const response = await fetch(endpoint(path), Object.assign({cache: "no-store"}, options || {}));
  if (!response.ok) {
    const failure = new Error("HTTP " + response.status);
    failure.status = response.status;
    throw failure;
  }
  return response;
}

function problemText(error) {
  if (!error || error.status === undefined) return t("problemNoConnection");
  if ([401, 403, 404].includes(error.status)) return t("problemExpired");
  if (error.status === 409) return t("problemRouteChanged");
  if (error.status === 413) return t("problemTooLarge");
  return t("problemRefused");
}

function sizeText(bytes) {
  if (bytes < 1024) return bytes + " " + t("unitB");
  if (bytes < 1024 * 1024) return (bytes / 1024).toFixed(1) + " " + t("unitKB");
  return (bytes / (1024 * 1024)).toFixed(1) + " " + t("unitMB");
}

async function loadTrip() {
  try {
    const response = await api("");
    currentTrip = await response.json();
    document.getElementById("status").textContent = t("connected");
    document.getElementById("status").className = "";
    renderRoute();
    renderDocuments();
    renderLocation();
    updateTripMap();
  } catch (error) {
    document.getElementById("status").textContent = problemText(error);
    document.getElementById("status").className = "error";
  }
}

function renderRoute() {
  const host = document.getElementById("points");
  host.replaceChildren();
  const pointSelect = document.getElementById("filePoint");
  const selectedPoint = pointSelect.value;
  pointSelect.replaceChildren();
  const tripOption = document.createElement("option");
  tripOption.value = "";
  tripOption.textContent = t("wholeTrip");
  pointSelect.append(tripOption);
  for (const point of currentTrip.points) {
    const option = document.createElement("option");
    option.value = point.point_id;
    option.textContent = point.sequence + ". " + point.title;
    pointSelect.append(option);
  }
  if (Array.from(pointSelect.options).some(option => option.value === selectedPoint)) {
    pointSelect.value = selectedPoint;
  }

  const openPoints = currentTrip.points.filter(point => !point.completed);
  for (const point of currentTrip.points) {
    const row = document.createElement("div");
    row.className = "point";
    const header = document.createElement("div");
    header.className = "point-header";
    const text = document.createElement("span");
    text.className = "point-title";
    text.textContent = point.sequence + ". " + point.title +
      (point.completed ? " — " + t("completed") : " — " + t("open"));
    header.append(text);

    if (!point.completed) {
      const actions = document.createElement("div");
      actions.className = "point-actions";
      const done = document.createElement("button");
      done.type = "button";
      done.textContent = t("complete");
      done.addEventListener("click", async () => {
        if (!confirm(t("confirmDone") + String.fromCharCode(10) + point.sequence + ". " + point.title)) return;
        try {
          await api("/complete/" + point.point_id, {method: "POST"});
          await loadTrip();
        } catch (error) {
          alert(problemText(error));
          await loadTrip();
        }
      });
      actions.append(done);

      const openIndex = openPoints.findIndex(item => item.point_id === point.point_id);
      for (const move of [-1, 1]) {
        const button = document.createElement("button");
        button.type = "button";
        button.textContent = move < 0 ? "↑" : "↓";
        button.setAttribute("aria-label", move < 0 ? t("moveUp") : t("moveDown"));
        button.disabled =
          (move < 0 && openIndex === 0) ||
          (move > 0 && openIndex === openPoints.length - 1);
        button.addEventListener("click", async () => {
          const ids = openPoints.map(item => item.point_id);
          const target = openIndex + move;
          [ids[openIndex], ids[target]] = [ids[target], ids[openIndex]];
          try {
            await api("/route/order", {
              method: "POST",
              headers: {"Content-Type": "application/json"},
              body: JSON.stringify({
                based_on_revision: currentTrip.local_route_revision,
                open_point_ids: ids
              })
            });
            await loadTrip();
          } catch (error) {
            alert(problemText(error));
            await loadTrip();
          }
        });
        actions.append(button);
      }
      header.append(actions);
    }
    row.append(header);

    if (point.navigation) {
      const nav = document.createElement("div");
      nav.className = "point-nav";
      const address = point.navigation.address ? point.navigation.address + " — " : "";
      nav.textContent = address +
        point.navigation.latitude.toFixed(6) + ", " +
        point.navigation.longitude.toFixed(6) + " ";
      const link = document.createElement("a");
      link.href = "https://www.google.com/maps/dir/?api=1&destination=" +
        encodeURIComponent(point.navigation.latitude + "," + point.navigation.longitude);
      link.target = "_blank";
      link.rel = "noopener";
      link.textContent = t("openNavigation");
      nav.append(link);
      row.append(nav);
    }
    host.append(row);
  }
}

function renderDocuments() {
  const host = document.getElementById("documents");
  host.replaceChildren();
  if (!currentTrip.documents.length) {
    host.textContent = t("noDocuments");
    return;
  }
  const list = document.createElement("ul");
  for (const item of currentTrip.documents) {
    const row = document.createElement("li");
    const link = document.createElement("a");
    link.href = endpoint("/documents/" + item.document_id);
    link.textContent = item.original_name;
    const direction = item.direction === "from_operator" ? t("fromOperator") : t("fromDriver");
    row.append(link, " — " + direction + " — " + sizeText(item.size));
    list.append(row);
  }
  host.append(list);
}

function renderLocation() {
  const host = document.getElementById("location");
  if (!currentTrip.latest_location) {
    host.textContent = t("noLocation");
    return;
  }
  const item = currentTrip.latest_location;
  const accuracy = item.accuracy_m == null ? "" : ", ±" + item.accuracy_m.toFixed(1) + " m";
  host.textContent =
    item.latitude.toFixed(6) + ", " + item.longitude.toFixed(6) + accuracy +
    " — " + new Date(item.observed_at_unix_ms).toLocaleString();
}

// A file travels in parts, so a broken connection costs one part, not the file.
const PART_BYTES = 1024 * 1024;
const RETRY_DELAYS_MS = [1000, 2000, 4000, 8000, 15000];
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));

async function partChecksum(part) {
  // Browsers offer checksums only over a secure connection.
  if (!window.isSecureContext || !crypto.subtle) return null;
  const digest = await crypto.subtle.digest("SHA-256", await part.arrayBuffer());
  return Array.from(new Uint8Array(digest), value => value.toString(16).padStart(2, "0")).join("");
}

// The same file chosen again continues where it stopped.
function rememberedUpload(file, pointId) {
  const key = ["cargo-dispatch-upload", token, file.name, file.size, file.lastModified,
    file.type, pointId].join("|");
  let documentId = localStorage.getItem(key);
  if (!documentId) {
    documentId = newDocumentId();
    localStorage.setItem(key, documentId);
  }
  return {key, documentId};
}

async function uploadFile(file, pointId, progress) {
  const {key, documentId} = rememberedUpload(file, pointId);
  const headers = {
    "Content-Type": file.type || "application/octet-stream",
    "X-File-Name": encodeURIComponent(file.name),
    "X-Created-At-Unix-Ms": String(Date.now())
  };
  if (pointId) headers["X-Point-Id"] = pointId;
  const path = "/uploads/" + documentId;
  let state = null;
  let failures = 0;
  while (!state || !state.complete) {
    try {
      if (!state) state = await (await api(path)).json();
      if (state.complete) break;
      const part = file.slice(state.received, state.received + PART_BYTES);
      let query = "?offset=" + state.received + "&total=" + file.size;
      const checksum = await partChecksum(part);
      if (checksum) query += "&part_sha256=" + checksum;
      progress(file.size ? Math.floor(state.received * 100 / file.size) : 0);
      state = await (await api(path + query, {method: "POST", headers, body: part})).json();
      failures = 0;
    } catch (error) {
      // No answer, a busy server or a part that does not fit: ask what Control
      // holds and go on. Any other refusal will not change by repeating.
      const status = error.status;
      const temporary = status === undefined || status === 408 || status === 409 ||
        status === 429 || status >= 500;
      if (!temporary || failures >= RETRY_DELAYS_MS.length) {
        // A file that Control refuses starts anew next time.
        if (status === 409) localStorage.removeItem(key);
        throw error;
      }
      await pause(RETRY_DELAYS_MS[failures]);
      failures += 1;
      state = null;
    }
  }
  localStorage.removeItem(key);
}

document.getElementById("sendFile").addEventListener("click", async () => {
  const input = document.getElementById("file");
  const camera = document.getElementById("camera");
  const button = document.getElementById("sendFile");
  const status = document.getElementById("fileStatus");
  const files = [...(input.files || []), ...(camera.files || [])];
  if (!files.length) {
    status.textContent = t("chooseMedia");
    status.className = "error";
    return;
  }
  const pointId = document.getElementById("filePoint").value;
  button.disabled = true;
  status.className = "";
  try {
    for (const [index, file] of files.entries()) {
      const place = files.length > 1 ? " " + (index + 1) + "/" + files.length : "";
      await uploadFile(file, pointId, percent => {
        status.textContent = t("transferring") + place + " " + file.name + " " + percent + "%";
      });
    }
    input.value = "";
    camera.value = "";
    status.textContent = t("fileAccepted");
    status.className = "ok";
    await loadTrip();
  } catch (error) {
    status.textContent =
      t("transferFailed") + ". " + problemText(error) + " " + t("retrySameId");
    status.className = "error";
  } finally {
    button.disabled = false;
  }
});

document.getElementById("startLocation").addEventListener("click", () => {
  const status = document.getElementById("locationStatus");
  if (!navigator.geolocation) {
    status.textContent = t("geoUnsupported");
    status.className = "error";
    return;
  }
  if (!window.isSecureContext &&
      location.hostname !== "127.0.0.1" &&
      location.hostname !== "localhost") {
    status.textContent = t("geoHttps");
    status.className = "error";
  }
  watchId = navigator.geolocation.watchPosition(async position => {
    const now = Date.now();
    if (now - lastLocationSentAt < 10000) return;
    lastLocationSentAt = now;
    try {
      await api("/location", {
        method: "POST",
        headers: {"Content-Type": "application/json"},
        body: JSON.stringify({
          latitude: position.coords.latitude,
          longitude: position.coords.longitude,
          accuracy_m: position.coords.accuracy,
          observed_at_unix_ms: Math.round(position.timestamp || now)
        })
      });
      status.textContent = t("positionAccepted");
      status.className = "ok";
      await loadTrip();
    } catch (error) {
      status.textContent = t("positionRejected") + ". " + problemText(error);
      status.className = "error";
    }
  }, () => {
    status.textContent = t("geoUnavailable");
    status.className = "error";
  }, {enableHighAccuracy: true, maximumAge: 5000, timeout: 15000});
  document.getElementById("startLocation").disabled = true;
  document.getElementById("stopLocation").disabled = false;
});

document.getElementById("stopLocation").addEventListener("click", () => {
  if (watchId != null) navigator.geolocation.clearWatch(watchId);
  watchId = null;
  document.getElementById("startLocation").disabled = false;
  document.getElementById("stopLocation").disabled = true;
});

document.getElementById("mapZoomIn").addEventListener("click", () => changeTripMapZoom(1));
document.getElementById("mapZoomOut").addEventListener("click", () => changeTripMapZoom(-1));
document.getElementById("mapFit").addEventListener("click", fitTripMap);
const tripMapHost = document.getElementById("tripMap");
tripMapHost.addEventListener("wheel", event => {
  event.preventDefault();
  changeTripMapZoom(event.deltaY < 0 ? 1 : -1);
}, {passive: false});
tripMapHost.addEventListener("pointerdown", event => {
  if (event.target.closest("button,a")) return;
  const center = mapProject(tripMapState.centerLat, tripMapState.centerLon, tripMapState.zoom);
  tripMapState.dragging = true;
  tripMapState.dragStartX = event.clientX;
  tripMapState.dragStartY = event.clientY;
  tripMapState.dragCenterX = center.x;
  tripMapState.dragCenterY = center.y;
  tripMapHost.setPointerCapture(event.pointerId);
});
tripMapHost.addEventListener("pointermove", event => {
  if (!tripMapState.dragging) return;
  const x = tripMapState.dragCenterX - (event.clientX - tripMapState.dragStartX);
  const y = tripMapState.dragCenterY - (event.clientY - tripMapState.dragStartY);
  const center = mapUnproject(x, y, tripMapState.zoom);
  tripMapState.centerLat = center.latitude;
  tripMapState.centerLon = center.longitude;
  renderTripMap();
});
tripMapHost.addEventListener("pointerup", event => {
  tripMapState.dragging = false;
  if (tripMapHost.hasPointerCapture(event.pointerId)) tripMapHost.releasePointerCapture(event.pointerId);
});
tripMapHost.addEventListener("pointercancel", () => {
  tripMapState.dragging = false;
});
window.addEventListener("resize", renderTripMap);

applyLanguage();
loadTrip();
setInterval(loadTrip, 2000);
</script>
</body>
</html>
"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionRegistrationError {
    InvalidToken,
    DuplicateToken,
    StateUnavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DriverNavigationSnapshot {
    pub latitude: f64,
    pub longitude: f64,
    pub address: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DriverPointSnapshot {
    pub point_id: String,
    pub sequence: u32,
    pub title: String,
    pub completed: bool,
    pub navigation: Option<DriverNavigationSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DriverLocationSnapshot {
    pub latitude: f64,
    pub longitude: f64,
    pub accuracy_m: Option<f64>,
    pub observed_at_unix_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DriverDocumentSnapshot {
    pub document_id: String,
    pub direction: String,
    pub original_name: String,
    pub mime_type: String,
    pub size: u64,
    pub point_id: Option<String>,
    /// Checksum of the whole file, for a receiver that takes it in parts.
    #[serde(default)]
    pub sha256: String,
}

/// How much of a file from the driver Control already holds.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DriverUploadSnapshot {
    pub received: u64,
    pub complete: bool,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DriverRoadGeometryPointSnapshot {
    pub latitude: f64,
    pub longitude: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DriverRoutingIdentitySnapshot {
    pub engine: String,
    pub engine_version: String,
    pub map_dataset_id: String,
    pub profile_fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DriverRoadGeometrySnapshot {
    pub routing: DriverRoutingIdentitySnapshot,
    pub points: Vec<DriverRoadGeometryPointSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DriverTripSnapshot {
    pub trip_id: String,
    pub trip_version: u64,
    pub local_route_revision: u64,
    pub points: Vec<DriverPointSnapshot>,
    pub road_geometry: Option<DriverRoadGeometrySnapshot>,
    pub documents: Vec<DriverDocumentSnapshot>,
    pub latest_location: Option<DriverLocationSnapshot>,
}

#[derive(Debug, Clone, Deserialize)]
struct RouteOrderRequest {
    based_on_revision: u64,
    open_point_ids: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct LocationUpdate {
    latitude: f64,
    longitude: f64,
    accuracy_m: Option<f64>,
    observed_at_unix_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlAccessMode {
    Loopback,
    Lan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlServerInfo {
    pub mode: ControlAccessMode,
    pub address: SocketAddr,
}

type SharedTrip = Arc<Mutex<TripFolder>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveRerouteStatus {
    Updated,
    RoutingNotConfigured,
    RoutingProfileMissing,
    NavigationMissing(PointId),
    NotEnoughPoints,
    RouteStatus(NormalizedStatus),
    StaleTripState,
    StaleRoutingContext,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LiveRerouteOutcome {
    pub snapshot: DriverTripSnapshot,
    pub status: LiveRerouteStatus,
}

#[derive(Clone)]
pub struct ControlBrowserState {
    sessions: Arc<RwLock<BTreeMap<String, SharedTrip>>>,
    valhalla: Arc<RwLock<Option<ValhallaHttpClient>>>,
}

impl Default for ControlBrowserState {
    fn default() -> Self {
        Self {
            sessions: Arc::new(RwLock::new(BTreeMap::new())),
            valhalla: Arc::new(RwLock::new(None)),
        }
    }
}

/// A point as the dispatcher saves it.
#[derive(Debug, Clone)]
pub struct OperatorPoint {
    pub point_id: PointId,
    pub is_new: bool,
    pub title: String,
    pub navigation: Option<TripNavigationTarget>,
}

impl ControlBrowserState {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn configure_valhalla(
        &self,
        config: ValhallaRuntimeConfig,
    ) -> Result<(), ValhallaHttpError> {
        let client = ValhallaHttpClient::new(config)?;
        let mut configured = self
            .valhalla
            .write()
            .map_err(|_| ValhallaHttpError::InvalidConfig("Valhalla runtime state unavailable"))?;
        *configured = Some(client);
        Ok(())
    }

    pub fn clear_valhalla(&self) -> io::Result<()> {
        let mut configured = self
            .valhalla
            .write()
            .map_err(|_| io::Error::other("Valhalla runtime state unavailable"))?;
        *configured = None;
        Ok(())
    }

    fn valhalla_client(&self) -> io::Result<Option<ValhallaHttpClient>> {
        self.valhalla
            .read()
            .map(|configured| configured.clone())
            .map_err(|_| io::Error::other("Valhalla runtime state unavailable"))
    }

    pub fn valhalla_config(&self) -> io::Result<Option<ValhallaRuntimeConfig>> {
        Ok(self
            .valhalla_client()?
            .map(|client| client.config().clone()))
    }

    pub async fn valhalla_availability(
        &self,
    ) -> io::Result<Option<cargo_dispatch_geo::valhalla_http::ValhallaAvailability>> {
        let Some(client) = self.valhalla_client()? else {
            return Ok(None);
        };
        client
            .availability()
            .await
            .map(Some)
            .map_err(|error| io::Error::other(error.to_string()))
    }

    pub fn register_trip(
        &self,
        token: impl Into<String>,
        trip: TripFolder,
    ) -> Result<(), SessionRegistrationError> {
        let token = token.into();
        if !valid_token(&token) {
            return Err(SessionRegistrationError::InvalidToken);
        }
        let mut sessions = self
            .sessions
            .write()
            .map_err(|_| SessionRegistrationError::StateUnavailable)?;
        if sessions.contains_key(&token) {
            return Err(SessionRegistrationError::DuplicateToken);
        }
        sessions.insert(token, Arc::new(Mutex::new(trip)));
        Ok(())
    }

    fn trip(&self, token: &str) -> Result<Option<SharedTrip>, StatusCode> {
        let sessions = self
            .sessions
            .read()
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        Ok(sessions.get(token).cloned())
    }

    fn shared_trip(&self, token: &str) -> io::Result<SharedTrip> {
        let sessions = self
            .sessions
            .read()
            .map_err(|_| io::Error::other("browser session registry unavailable"))?;
        sessions
            .get(token)
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "trip session not found"))
    }

    pub fn session_snapshot(&self, token: &str) -> io::Result<DriverTripSnapshot> {
        let trip = self.shared_trip(token)?;
        let trip = trip
            .lock()
            .map_err(|_| io::Error::other("trip state unavailable"))?;
        Ok(snapshot(&trip))
    }

    pub fn session_metadata(&self, token: &str) -> io::Result<ActiveTripSessionMetadata> {
        let trip = self.shared_trip(token)?;
        let trip = trip
            .lock()
            .map_err(|_| io::Error::other("trip state unavailable"))?;
        Ok(trip.session_metadata().clone())
    }

    /// Applies a package of a connected trip; the driver sees it on the next refresh.
    pub fn apply_package(&self, token: &str, package: &std::path::Path) -> io::Result<()> {
        let trip = self.shared_trip(token)?;
        let mut trip = trip
            .lock()
            .map_err(|_| io::Error::other("trip state unavailable"))?;
        trip.apply_package(package)
    }

    pub fn session_planning_basis(&self, token: &str) -> io::Result<Option<TripPlanningBasis>> {
        let trip = self.shared_trip(token)?;
        let trip = trip
            .lock()
            .map_err(|_| io::Error::other("trip state unavailable"))?;
        Ok(trip.planning_basis().cloned())
    }

    pub fn session_dispatch_figures(&self, token: &str) -> io::Result<Option<DispatchFigures>> {
        let trip = self.shared_trip(token)?;
        let trip = trip
            .lock()
            .map_err(|_| io::Error::other("trip state unavailable"))?;
        Ok(trip.dispatch_figures())
    }

    pub fn set_session_dispatch_figures(
        &self,
        token: &str,
        plan_version: u64,
        figures: Option<DispatchFigures>,
    ) -> io::Result<DriverTripSnapshot> {
        let trip = self.shared_trip(token)?;
        let mut trip = trip
            .lock()
            .map_err(|_| io::Error::other("trip state unavailable"))?;
        trip.set_dispatch_figures(plan_version, figures)?;
        Ok(snapshot(&trip))
    }

    /// Changes an open point or appends a new one. `navigation: None` leaves the
    /// coordinates of an existing point as they are.
    pub fn save_session_point(
        &self,
        token: &str,
        plan_version: u64,
        point: OperatorPoint,
    ) -> io::Result<DriverTripSnapshot> {
        let refused = |reason: &str| io::Error::new(io::ErrorKind::InvalidData, reason.to_owned());
        let trip = self.shared_trip(token)?;
        let mut trip = trip
            .lock()
            .map_err(|_| io::Error::other("trip state unavailable"))?;
        let shown = trip.state();
        if shown.current_version.get() != plan_version {
            return Err(refused("stale plan version"));
        }
        let mut route = shown.route_points.clone();
        let existing = route
            .iter_mut()
            .find(|current| current.point_id == point.point_id);
        match existing {
            Some(_) if point.is_new => return Err(refused("point already exists")),
            Some(_) if shown.completed_point_ids.contains(&point.point_id) => {
                return Err(refused("completed point"));
            }
            Some(current) => {
                current.title = point.title;
                if point.navigation.is_some() {
                    current.navigation = point.navigation;
                }
            }
            None if !point.is_new => return Err(refused("point not found")),
            None => {
                let sequence = u32::try_from(route.len() + 1)
                    .map_err(|_| refused("too many points"))?;
                route.push(TripRoutePoint {
                    point_id: point.point_id,
                    sequence,
                    kind: TripPointKind::Custom("manual".to_owned()),
                    title: point.title,
                    navigation: point.navigation,
                });
            }
        }
        trip.edit(&shown, &route)?;
        Ok(snapshot(&trip))
    }

    pub fn set_session_metadata(
        &self,
        token: &str,
        metadata: ActiveTripSessionMetadata,
    ) -> io::Result<()> {
        let trip = self.shared_trip(token)?;
        let mut trip = trip
            .lock()
            .map_err(|_| io::Error::other("trip state unavailable"))?;
        trip.set_session_metadata(metadata)
    }

    pub fn session_active_routing_profile(
        &self,
        token: &str,
    ) -> io::Result<Option<VehicleRoutingProfile>> {
        let trip = self.shared_trip(token)?;
        let trip = trip
            .lock()
            .map_err(|_| io::Error::other("trip state unavailable"))?;
        Ok(trip.active_routing_profile().cloned())
    }

    pub fn set_session_active_routing_profile(
        &self,
        token: &str,
        profile: Option<VehicleRoutingProfile>,
    ) -> io::Result<()> {
        let trip = self.shared_trip(token)?;
        let mut trip = trip
            .lock()
            .map_err(|_| io::Error::other("trip state unavailable"))?;
        trip.set_active_routing_profile(profile)
    }

    pub fn reorder_session_route(
        &self,
        token: &str,
        based_on_revision: u64,
        order: &[PointId],
    ) -> io::Result<DriverTripSnapshot> {
        let trip = self.shared_trip(token)?;
        let mut trip = trip
            .lock()
            .map_err(|_| io::Error::other("trip state unavailable"))?;
        let shown = trip.state();
        if shown.local_route_revision != based_on_revision {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "stale route revision",
            ));
        }
        trip.driver_order(&shown, order)?;
        Ok(snapshot(&trip))
    }

    pub async fn reorder_session_route_live(
        &self,
        token: &str,
        based_on_revision: u64,
        order: &[PointId],
    ) -> io::Result<LiveRerouteOutcome> {
        let trip = self.shared_trip(token)?;
        let (displayed, request, profile_fingerprint) = {
            let mut trip = trip
                .lock()
                .map_err(|_| io::Error::other("trip state unavailable"))?;
            let shown = trip.state();
            if shown.local_route_revision != based_on_revision {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "stale route revision",
                ));
            }
            trip.driver_order(&shown, order)?;
            let displayed = trip.state();

            let Some(profile) = trip.active_routing_profile().cloned() else {
                return Ok(LiveRerouteOutcome {
                    snapshot: snapshot(&trip),
                    status: LiveRerouteStatus::RoutingProfileMissing,
                });
            };
            let profile_fingerprint = profile.profile_fingerprint();

            let mut points = Vec::new();
            if let Some(location) = trip.latest_location() {
                points.push(
                    GeoPoint::new(location.latitude(), location.longitude())
                        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?,
                );
            }
            for point in &displayed.route_points {
                if displayed.completed_point_ids.contains(&point.point_id) {
                    continue;
                }
                let Some(navigation) = &point.navigation else {
                    return Ok(LiveRerouteOutcome {
                        snapshot: snapshot(&trip),
                        status: LiveRerouteStatus::NavigationMissing(point.point_id),
                    });
                };
                let geo = GeoPoint::new(navigation.latitude(), navigation.longitude())
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
                if points.last().copied() != Some(geo) {
                    points.push(geo);
                }
            }
            if points.len() < 2 {
                return Ok(LiveRerouteOutcome {
                    snapshot: snapshot(&trip),
                    status: LiveRerouteStatus::NotEnoughPoints,
                });
            }
            // The reorder above is already durable. A stored profile the engine
            // cannot honour is a routing status, not a failed reorder.
            let Ok(request) = RouteRequest::new(points, profile) else {
                return Ok(LiveRerouteOutcome {
                    snapshot: snapshot(&trip),
                    status: LiveRerouteStatus::RouteStatus(NormalizedStatus::InvalidProfile),
                });
            };
            (displayed, request, profile_fingerprint)
        };

        let Some(client) = self.valhalla_client()? else {
            return Ok(LiveRerouteOutcome {
                snapshot: self.session_snapshot(token)?,
                status: LiveRerouteStatus::RoutingNotConfigured,
            });
        };

        let result = match client.route(&request).await {
            Ok(result) => result,
            Err(ValhallaHttpError::Unavailable(status)) => {
                return Ok(LiveRerouteOutcome {
                    snapshot: self.session_snapshot(token)?,
                    status: LiveRerouteStatus::RouteStatus(status),
                });
            }
            Err(_) => {
                return Ok(LiveRerouteOutcome {
                    snapshot: self.session_snapshot(token)?,
                    status: LiveRerouteStatus::RouteStatus(NormalizedStatus::EngineError),
                });
            }
        };

        if result.status != NormalizedStatus::Ok || result.geometry.len() < 2 {
            let status = if result.status == NormalizedStatus::Ok {
                NormalizedStatus::EngineError
            } else {
                result.status
            };
            return Ok(LiveRerouteOutcome {
                snapshot: self.session_snapshot(token)?,
                status: LiveRerouteStatus::RouteStatus(status),
            });
        }

        let geometry = TripRoadGeometry {
            routing: TripRoutingIdentity {
                engine: result.identity.engine().to_owned(),
                engine_version: result.identity.engine_version().to_owned(),
                map_dataset_id: result.identity.map_dataset_id().to_owned(),
                profile_fingerprint: result.identity.profile_fingerprint().to_owned(),
            },
            points: result
                .geometry
                .iter()
                .map(|point| TripRoadGeometryPoint {
                    latitude_e7: (point.lat() * 10_000_000.0).round() as i32,
                    longitude_e7: (point.lon() * 10_000_000.0).round() as i32,
                })
                .collect(),
        };

        let trip = self.shared_trip(token)?;
        let mut trip = trip
            .lock()
            .map_err(|_| io::Error::other("trip state unavailable"))?;
        if trip.state() != displayed {
            return Ok(LiveRerouteOutcome {
                snapshot: snapshot(&trip),
                status: LiveRerouteStatus::StaleTripState,
            });
        }
        if trip
            .active_routing_profile()
            .map(VehicleRoutingProfile::profile_fingerprint)
            .as_deref()
            != Some(profile_fingerprint.as_str())
        {
            return Ok(LiveRerouteOutcome {
                snapshot: snapshot(&trip),
                status: LiveRerouteStatus::StaleRoutingContext,
            });
        }
        trip.set_route_geometry(&displayed, &geometry)?;
        Ok(LiveRerouteOutcome {
            snapshot: snapshot(&trip),
            status: LiveRerouteStatus::Updated,
        })
    }
    pub async fn recalculate_session_route_live(
        &self,
        token: &str,
    ) -> io::Result<LiveRerouteOutcome> {
        let (revision, order) = {
            let trip = self.shared_trip(token)?;
            let trip = trip
                .lock()
                .map_err(|_| io::Error::other("trip state unavailable"))?;
            let state = trip.state();
            let order = state
                .route_points
                .iter()
                .filter(|point| !state.completed_point_ids.contains(&point.point_id))
                .map(|point| point.point_id)
                .collect::<Vec<_>>();
            (state.local_route_revision, order)
        };

        match self
            .reorder_session_route_live(token, revision, &order)
            .await
        {
            Ok(outcome) => Ok(outcome),
            Err(error)
                if error.kind() == io::ErrorKind::InvalidData
                    && error.to_string() == "stale route revision" =>
            {
                Ok(LiveRerouteOutcome {
                    snapshot: self.session_snapshot(token)?,
                    status: LiveRerouteStatus::StaleTripState,
                })
            }
            Err(error) => Err(error),
        }
    }

    pub fn store_operator_document(
        &self,
        token: &str,
        mut draft: DocumentStoreDraft,
        source: &FsPath,
    ) -> io::Result<DriverTripSnapshot> {
        draft.direction = DocumentDirection::FromOperator;
        let trip = self.shared_trip(token)?;
        let mut trip = trip
            .lock()
            .map_err(|_| io::Error::other("trip state unavailable"))?;
        trip.store_document(draft, source)?;
        Ok(snapshot(&trip))
    }

    pub fn verified_session_document_path(
        &self,
        token: &str,
        document_id: DocumentId,
    ) -> io::Result<(StoredDocument, PathBuf)> {
        let trip = self.shared_trip(token)?;
        let trip = trip
            .lock()
            .map_err(|_| io::Error::other("trip state unavailable"))?;
        trip.verified_document_path(document_id)
    }
}

fn valid_token(token: &str) -> bool {
    (16..=128).contains(&token.len())
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn id_hex(bytes: [u8; 16]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn parse_uuid_bytes(value: &str) -> Result<[u8; 16], StatusCode> {
    if value.len() != 32 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut bytes = [0_u8; 16];
    for (index, byte) in bytes.iter_mut().enumerate() {
        let start = index * 2;
        *byte = u8::from_str_radix(&value[start..start + 2], 16)
            .map_err(|_| StatusCode::BAD_REQUEST)?;
    }
    Ok(bytes)
}

fn parse_point_id(value: &str) -> Result<PointId, StatusCode> {
    PointId::from_bytes(parse_uuid_bytes(value)?).map_err(|_| StatusCode::BAD_REQUEST)
}

fn parse_document_id(value: &str) -> Result<DocumentId, StatusCode> {
    DocumentId::from_bytes(parse_uuid_bytes(value)?).map_err(|_| StatusCode::BAD_REQUEST)
}

fn location_sample(update: LocationUpdate) -> Result<DriverLocationSample, StatusCode> {
    if !update.latitude.is_finite()
        || !(-90.0..=90.0).contains(&update.latitude)
        || !update.longitude.is_finite()
        || !(-180.0..=180.0).contains(&update.longitude)
        || update.observed_at_unix_ms == 0
    {
        return Err(StatusCode::BAD_REQUEST);
    }

    let latitude_e7 = (update.latitude * 10_000_000.0).round();
    let longitude_e7 = (update.longitude * 10_000_000.0).round();
    if latitude_e7 < f64::from(i32::MIN)
        || latitude_e7 > f64::from(i32::MAX)
        || longitude_e7 < f64::from(i32::MIN)
        || longitude_e7 > f64::from(i32::MAX)
    {
        return Err(StatusCode::BAD_REQUEST);
    }

    let accuracy_cm = match update.accuracy_m {
        Some(value)
            if value.is_finite() && value >= 0.0 && value <= f64::from(u32::MAX) / 100.0 =>
        {
            Some((value * 100.0).round() as u32)
        }
        Some(_) => return Err(StatusCode::BAD_REQUEST),
        None => None,
    };

    DriverLocationSample {
        latitude_e7: latitude_e7 as i32,
        longitude_e7: longitude_e7 as i32,
        accuracy_cm,
        observed_at_unix_ms: update.observed_at_unix_ms,
    }
    .validate()
    .map_err(|_| StatusCode::BAD_REQUEST)
}

fn document_snapshot(document: &StoredDocument) -> DriverDocumentSnapshot {
    DriverDocumentSnapshot {
        document_id: id_hex(document.document_id.as_bytes()),
        direction: match document.direction {
            DocumentDirection::FromOperator => "from_operator",
            DocumentDirection::FromDriver => "from_driver",
        }
        .to_owned(),
        original_name: document.original_name.clone(),
        mime_type: document.mime_type.clone(),
        size: document.size,
        point_id: document.point_id.map(|point| id_hex(point.as_bytes())),
        sha256: sha256_hex(document.sha256),
    }
}

fn sha256_hex(value: [u8; 32]) -> String {
    value.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn parse_sha256(value: &str) -> Result<[u8; 32], StatusCode> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut bytes = [0_u8; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16)
            .map_err(|_| StatusCode::BAD_REQUEST)?;
    }
    Ok(bytes)
}

/// A numeric or text parameter of the request address.
fn query_value<'a>(query: Option<&'a str>, name: &str) -> Option<&'a str> {
    query?
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
}

fn query_number(query: Option<&str>, name: &str) -> Result<u64, StatusCode> {
    query_value(query, name)
        .and_then(|value| value.parse().ok())
        .ok_or(StatusCode::BAD_REQUEST)
}

fn location_snapshot(sample: DriverLocationSample) -> DriverLocationSnapshot {
    DriverLocationSnapshot {
        latitude: sample.latitude(),
        longitude: sample.longitude(),
        accuracy_m: sample.accuracy_m(),
        observed_at_unix_ms: sample.observed_at_unix_ms,
    }
}

fn snapshot(trip: &TripFolder) -> DriverTripSnapshot {
    let state = trip.state();
    DriverTripSnapshot {
        trip_id: id_hex(state.trip_id.as_bytes()),
        trip_version: state.current_version.get(),
        local_route_revision: state.local_route_revision,
        points: state
            .route_points
            .iter()
            .map(|point| DriverPointSnapshot {
                point_id: id_hex(point.point_id.as_bytes()),
                sequence: point.sequence,
                title: point.title.clone(),
                completed: state.completed_point_ids.contains(&point.point_id),
                navigation: point
                    .navigation
                    .as_ref()
                    .map(|navigation| DriverNavigationSnapshot {
                        latitude: navigation.latitude(),
                        longitude: navigation.longitude(),
                        address: navigation.address.clone(),
                    }),
            })
            .collect(),
        road_geometry: state
            .route_geometry
            .as_ref()
            .map(|geometry| DriverRoadGeometrySnapshot {
                routing: DriverRoutingIdentitySnapshot {
                    engine: geometry.routing.engine.clone(),
                    engine_version: geometry.routing.engine_version.clone(),
                    map_dataset_id: geometry.routing.map_dataset_id.clone(),
                    profile_fingerprint: geometry.routing.profile_fingerprint.clone(),
                },
                points: geometry
                    .points
                    .iter()
                    .map(|point| DriverRoadGeometryPointSnapshot {
                        latitude: point.latitude(),
                        longitude: point.longitude(),
                    })
                    .collect(),
            }),
        documents: trip.documents().iter().map(document_snapshot).collect(),
        latest_location: trip.latest_location().map(location_snapshot),
    }
}

fn decode_uri_component(value: &str) -> Result<String, StatusCode> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err(StatusCode::BAD_REQUEST);
            }
            let high = (bytes[index + 1] as char)
                .to_digit(16)
                .ok_or(StatusCode::BAD_REQUEST)?;
            let low = (bytes[index + 2] as char)
                .to_digit(16)
                .ok_or(StatusCode::BAD_REQUEST)?;
            decoded.push(((high << 4) | low) as u8);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).map_err(|_| StatusCode::BAD_REQUEST)
}

fn validate_original_name(value: &str) -> Result<(), StatusCode> {
    if value.trim().is_empty()
        || value.len() > 512
        || value.contains('/')
        || value.contains('\\')
        || value.contains('\0')
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(())
}

fn encode_header_filename(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(*byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn header_text(headers: &HeaderMap, name: &'static str) -> Result<String, StatusCode> {
    headers
        .get(name)
        .ok_or(StatusCode::BAD_REQUEST)?
        .to_str()
        .map(str::to_owned)
        .map_err(|_| StatusCode::BAD_REQUEST)
}

async fn driver_page(
    State(state): State<ControlBrowserState>,
    Path(token): Path<String>,
) -> Response {
    match state.trip(&token) {
        Ok(Some(_)) => Html(DRIVER_HTML).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, "trip session not found").into_response(),
        Err(status) => status.into_response(),
    }
}

async fn trip_snapshot(
    State(state): State<ControlBrowserState>,
    Path(token): Path<String>,
) -> Response {
    let trip = match state.trip(&token) {
        Ok(Some(trip)) => trip,
        Ok(None) => return (StatusCode::NOT_FOUND, "trip session not found").into_response(),
        Err(status) => return status.into_response(),
    };
    let trip = match trip.lock() {
        Ok(trip) => trip,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    Json(snapshot(&trip)).into_response()
}

async fn complete_point(
    State(state): State<ControlBrowserState>,
    Path((token, point_id)): Path<(String, String)>,
) -> Response {
    let point_id = match parse_point_id(&point_id) {
        Ok(point_id) => point_id,
        Err(status) => return status.into_response(),
    };
    let trip = match state.trip(&token) {
        Ok(Some(trip)) => trip,
        Ok(None) => return (StatusCode::NOT_FOUND, "trip session not found").into_response(),
        Err(status) => return status.into_response(),
    };
    let mut trip = match trip.lock() {
        Ok(trip) => trip,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    if trip.complete(point_id).is_err() {
        return (StatusCode::CONFLICT, "point cannot be completed").into_response();
    }
    Json(snapshot(&trip)).into_response()
}

async fn reorder_route(
    State(state): State<ControlBrowserState>,
    Path(token): Path<String>,
    Json(request): Json<RouteOrderRequest>,
) -> Response {
    let order = match request
        .open_point_ids
        .iter()
        .map(|value| parse_point_id(value))
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(order) => order,
        Err(status) => return status.into_response(),
    };
    match state
        .reorder_session_route_live(&token, request.based_on_revision, &order)
        .await
    {
        Ok(outcome) => Json(outcome.snapshot).into_response(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            (StatusCode::NOT_FOUND, "trip session not found").into_response()
        }
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            (StatusCode::CONFLICT, "route order rejected").into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn update_location(
    State(state): State<ControlBrowserState>,
    Path(token): Path<String>,
    Json(update): Json<LocationUpdate>,
) -> Response {
    let sample = match location_sample(update) {
        Ok(sample) => sample,
        Err(status) => return status.into_response(),
    };
    let trip = match state.trip(&token) {
        Ok(Some(trip)) => trip,
        Ok(None) => return (StatusCode::NOT_FOUND, "trip session not found").into_response(),
        Err(status) => return status.into_response(),
    };
    let mut trip = match trip.lock() {
        Ok(trip) => trip,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    if trip.record_location(sample).is_err() {
        return (StatusCode::CONFLICT, "location not stored").into_response();
    }
    Json(location_snapshot(sample)).into_response()
}

struct UploadHeaders {
    original_name: String,
    mime_type: String,
    created_at_unix_ms: u64,
    point_id: Option<PointId>,
}

fn upload_headers(headers: &HeaderMap) -> Result<UploadHeaders, StatusCode> {
    let original_name = header_text(headers, "x-file-name")
        .and_then(|value| decode_uri_component(&value))
        .and_then(|value| {
            validate_original_name(&value)?;
            Ok(value)
        })?;
    let mime_type = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.trim().is_empty() && value.len() <= 256)
        .unwrap_or("application/octet-stream")
        .to_owned();
    let created_at_unix_ms = match header_text(headers, "x-created-at-unix-ms")
        .and_then(|value| value.parse::<u64>().map_err(|_| StatusCode::BAD_REQUEST))
    {
        Ok(value) if value > 0 => value,
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    let point_id = match headers.get("x-point-id") {
        Some(value) => Some(
            value
                .to_str()
                .map_err(|_| StatusCode::BAD_REQUEST)
                .and_then(parse_point_id)?,
        ),
        None => None,
    };
    Ok(UploadHeaders {
        original_name,
        mime_type,
        created_at_unix_ms,
        point_id,
    })
}

fn upload_snapshot(progress: UploadProgress) -> DriverUploadSnapshot {
    DriverUploadSnapshot {
        received: progress.received,
        complete: progress.complete,
        sha256: progress.sha256.map(sha256_hex),
    }
}

async fn upload_status(
    State(state): State<ControlBrowserState>,
    Path((token, document_id)): Path<(String, String)>,
) -> Response {
    let document_id = match parse_document_id(&document_id) {
        Ok(document_id) => document_id,
        Err(status) => return status.into_response(),
    };
    let trip = match state.trip(&token) {
        Ok(Some(trip)) => trip,
        Ok(None) => return (StatusCode::NOT_FOUND, "trip session not found").into_response(),
        Err(status) => return status.into_response(),
    };
    // The lock may wait for a large file being stored: not on the async workers.
    let progress = tokio::task::spawn_blocking(move || {
        let trip = trip
            .lock()
            .map_err(|_| io::Error::other("trip state unavailable"))?;
        trip.upload_progress(document_id)
    })
    .await;
    match progress {
        Ok(Ok(progress)) => Json(upload_snapshot(progress)).into_response(),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// One part of a file from the driver: `?offset=N&total=T[&part_sha256=hex]`.
async fn upload_part(
    State(state): State<ControlBrowserState>,
    Path((token, document_id)): Path<(String, String)>,
    request: Request,
) -> Response {
    let document_id = match parse_document_id(&document_id) {
        Ok(document_id) => document_id,
        Err(status) => return status.into_response(),
    };
    let trip = match state.trip(&token) {
        Ok(Some(trip)) => trip,
        Ok(None) => return (StatusCode::NOT_FOUND, "trip session not found").into_response(),
        Err(status) => return status.into_response(),
    };
    let query = request.uri().query().map(str::to_owned);
    let query = query.as_deref();
    let (offset, total_size) = match (query_number(query, "offset"), query_number(query, "total")) {
        (Ok(offset), Ok(total)) => (offset, total),
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    if total_size > MAX_UPLOAD_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let part_sha256 = match query_value(query, "part_sha256")
        .map(parse_sha256)
        .transpose()
    {
        Ok(value) => value,
        Err(status) => return status.into_response(),
    };
    let headers = match upload_headers(request.headers()) {
        Ok(value) => value,
        Err(status) => return status.into_response(),
    };

    let mut part = Vec::new();
    let mut stream = request.into_body().into_data_stream();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        if u64::try_from(part.len() + chunk.len()).unwrap_or(u64::MAX) > MAX_PART_BYTES {
            return StatusCode::PAYLOAD_TOO_LARGE.into_response();
        }
        part.extend_from_slice(&chunk);
    }

    let descriptor = UploadDescriptor {
        original_name: headers.original_name,
        mime_type: headers.mime_type,
        point_id: headers.point_id,
        total_size,
        created_at_unix_ms: headers.created_at_unix_ms,
    };
    let appended = tokio::task::spawn_blocking(move || {
        let mut trip = trip
            .lock()
            .map_err(|_| io::Error::other("trip state unavailable"))?;
        trip.append_upload(document_id, &descriptor, offset, &part, part_sha256)
    })
    .await;
    match appended {
        Ok(Ok(progress)) => Json(upload_snapshot(progress)).into_response(),
        Ok(Err(error)) if error.kind() == io::ErrorKind::InvalidData => {
            StatusCode::CONFLICT.into_response()
        }
        Ok(Err(error)) if error.kind() == io::ErrorKind::InvalidInput => {
            StatusCode::BAD_REQUEST.into_response()
        }
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// One part of a document: `?offset=N&length=L`, answered with 206.
async fn download_part(trip: SharedTrip, document_id: DocumentId, query: &str) -> Response {
    let (offset, length) = match (
        query_number(Some(query), "offset"),
        query_number(Some(query), "length"),
    ) {
        (Ok(offset), Ok(length)) if (1..=MAX_PART_BYTES).contains(&length) => (offset, length),
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let found = tokio::task::spawn_blocking(move || {
        let trip = trip
            .lock()
            .map_err(|_| io::Error::other("trip state unavailable"))?;
        trip.document_path(document_id)
    })
    .await;
    let (document, path) = match found {
        Ok(Ok(value)) => value,
        Ok(Err(error)) if error.kind() == io::ErrorKind::NotFound => {
            return StatusCode::NOT_FOUND.into_response();
        }
        Ok(Err(_)) => return StatusCode::CONFLICT.into_response(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    if offset >= document.size && !(offset == 0 && document.size == 0) {
        return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
    }
    let wanted = length.min(document.size - offset);
    let Ok(wanted_bytes) = usize::try_from(wanted) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let mut part = vec![0_u8; wanted_bytes];
    let read = async {
        let mut file = TokioFile::open(path).await?;
        file.seek(io::SeekFrom::Start(offset)).await?;
        file.read_exact(&mut part).await?;
        Ok::<_, io::Error>(())
    };
    if read.await.is_err() {
        return StatusCode::CONFLICT.into_response();
    }
    let mut response = Response::new(Body::from(part));
    *response.status_mut() = StatusCode::PARTIAL_CONTENT;
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(value) = HeaderValue::from_str(&wanted.to_string()) {
        headers.insert(CONTENT_LENGTH, value);
    }
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn upload_document(
    State(state): State<ControlBrowserState>,
    Path((token, document_id)): Path<(String, String)>,
    request: Request,
) -> Response {
    let document_id = match parse_document_id(&document_id) {
        Ok(document_id) => document_id,
        Err(status) => return status.into_response(),
    };
    let trip = match state.trip(&token) {
        Ok(Some(trip)) => trip,
        Ok(None) => return (StatusCode::NOT_FOUND, "trip session not found").into_response(),
        Err(status) => return status.into_response(),
    };

    let headers = request.headers();
    if let Some(length) = headers
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        && length > MAX_UPLOAD_BYTES
    {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }

    let UploadHeaders {
        original_name,
        mime_type,
        created_at_unix_ms,
        point_id,
    } = match upload_headers(headers) {
        Ok(value) => value,
        Err(status) => return status.into_response(),
    };

    let temporary = match NamedTempFile::new() {
        Ok(file) => file,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let std_file = match temporary.reopen() {
        Ok(file) => file,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let mut file = TokioFile::from_std(std_file);
    let mut stream = request.into_body().into_data_stream();
    let mut total = 0_u64;
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(_) => return StatusCode::BAD_REQUEST.into_response(),
        };
        total = match total.checked_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX)) {
            Some(total) if total <= MAX_UPLOAD_BYTES => total,
            _ => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        };
        if file.write_all(&chunk).await.is_err() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    }
    if file.sync_all().await.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    drop(file);

    let draft = DocumentStoreDraft {
        document_id,
        direction: DocumentDirection::FromDriver,
        original_name,
        mime_type,
        created_at_unix_ms,
        point_id,
    };
    let stored = match tokio::task::spawn_blocking(move || {
        let _keep_temporary_alive = &temporary;
        let mut trip = trip
            .lock()
            .map_err(|_| io::Error::other("trip state unavailable"))?;
        trip.store_document(draft, temporary.path())
    })
    .await
    {
        Ok(Ok(stored)) => stored,
        Ok(Err(error)) if error.kind() == io::ErrorKind::InvalidData => {
            return StatusCode::CONFLICT.into_response();
        }
        _ => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };

    Json(document_snapshot(&stored)).into_response()
}

fn file_body(file: TokioFile) -> Body {
    let stream = stream::unfold(Some(file), |state| async move {
        let mut file = state?;
        let mut buffer = vec![0_u8; STREAM_CHUNK_BYTES];
        match file.read(&mut buffer).await {
            Ok(0) => None,
            Ok(read) => {
                buffer.truncate(read);
                Some((Ok::<Bytes, io::Error>(Bytes::from(buffer)), Some(file)))
            }
            Err(error) => Some((Err(error), None)),
        }
    });
    Body::from_stream(stream)
}

async fn download_document(
    State(state): State<ControlBrowserState>,
    Path((token, document_id)): Path<(String, String)>,
    uri: Uri,
) -> Response {
    let document_id = match parse_document_id(&document_id) {
        Ok(document_id) => document_id,
        Err(status) => return status.into_response(),
    };
    let trip = match state.trip(&token) {
        Ok(Some(trip)) => trip,
        Ok(None) => return (StatusCode::NOT_FOUND, "trip session not found").into_response(),
        Err(status) => return status.into_response(),
    };

    if let Some(query) = uri.query() {
        return download_part(trip, document_id, query).await;
    }

    let verified = match tokio::task::spawn_blocking(move || {
        let trip = trip
            .lock()
            .map_err(|_| io::Error::other("trip state unavailable"))?;
        trip.verified_document_path(document_id)
    })
    .await
    {
        Ok(Ok(value)) => value,
        Ok(Err(error)) if error.kind() == io::ErrorKind::NotFound => {
            return StatusCode::NOT_FOUND.into_response();
        }
        Ok(Err(_)) => return StatusCode::CONFLICT.into_response(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let (document, path) = verified;
    let file = match TokioFile::open(path).await {
        Ok(file) => file,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };

    let mut response = Response::new(file_body(file));
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&document.mime_type) {
        headers.insert(CONTENT_TYPE, value);
    } else {
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );
    }
    if let Ok(value) = HeaderValue::from_str(&document.size.to_string()) {
        headers.insert(CONTENT_LENGTH, value);
    }
    let disposition = format!(
        "attachment; filename*=UTF-8''{}",
        encode_header_filename(&document.original_name)
    );
    if let Ok(value) = HeaderValue::from_str(&disposition) {
        headers.insert(CONTENT_DISPOSITION, value);
    }
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn router(state: ControlBrowserState) -> Router {
    Router::new()
        .route("/driver/{token}", get(driver_page))
        .route("/api/trip/{token}", get(trip_snapshot))
        .route(
            "/api/trip/{token}/complete/{point_id}",
            post(complete_point),
        )
        .route("/api/trip/{token}/route/order", post(reorder_route))
        .route("/api/trip/{token}/location", post(update_location))
        .route(
            "/api/trip/{token}/documents/{document_id}",
            get(download_document).post(upload_document),
        )
        .route(
            "/api/trip/{token}/uploads/{document_id}",
            get(upload_status).post(upload_part),
        )
        .with_state(state)
}

fn is_private_lan_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() && !ip.is_loopback() && !ip.is_unspecified(),
        IpAddr::V6(ip) => {
            let first = ip.segments()[0];
            let unique_local = first & 0xfe00 == 0xfc00;
            let link_local = first & 0xffc0 == 0xfe80;
            (unique_local || link_local) && !ip.is_loopback() && !ip.is_unspecified()
        }
    }
}

/// Private IPv4 addresses of this computer, the most likely local network first.
///
/// The operating system is asked which own address it would use to reach a set
/// of private destinations. Connecting a UDP socket only selects a route; no
/// packet is sent.
#[must_use]
pub fn local_lan_addresses() -> Vec<Ipv4Addr> {
    let default_route = source_address_for(Ipv4Addr::new(192, 0, 2, 1));
    let on_subnet: Vec<Ipv4Addr> = (0..=u8::MAX)
        .map(|third| Ipv4Addr::new(192, 168, third, 1))
        .chain([
            Ipv4Addr::new(10, 0, 0, 1),
            Ipv4Addr::new(10, 0, 1, 1),
            Ipv4Addr::new(172, 16, 0, 1),
            Ipv4Addr::new(172, 20, 10, 1),
        ])
        .filter_map(|target| {
            source_address_for(target).filter(|source| source.octets()[..3] == target.octets()[..3])
        })
        .collect();
    rank_lan_addresses(default_route, &on_subnet)
}

fn source_address_for(target: Ipv4Addr) -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((target, 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(address) => Some(address),
        IpAddr::V6(_) => None,
    }
}

fn rank_lan_addresses(default_route: Option<Ipv4Addr>, on_subnet: &[Ipv4Addr]) -> Vec<Ipv4Addr> {
    let mut ranked: Vec<Ipv4Addr> = default_route
        .into_iter()
        .chain(on_subnet.iter().copied())
        .filter(|address| is_private_lan_ip(IpAddr::V4(*address)))
        .collect();
    ranked.sort_by_key(|address| (lan_rank(*address, default_route), *address));
    ranked.dedup();
    ranked
}

/// Lower is better. A VPN may own the default route, so a connected 192.168
/// network goes before a default route in another range. An own address ending
/// in `.1` usually belongs to a virtual adapter.
fn lan_rank(address: Ipv4Addr, default_route: Option<Ipv4Addr>) -> u8 {
    let home = address.octets()[..2] == [192, 168];
    let is_default = default_route == Some(address);
    match (home, is_default, address.octets()[3] == 1) {
        (true, true, _) => 0,
        (true, false, false) => 1,
        (false, true, _) => 2,
        (false, false, false) => 3,
        (_, false, true) => 4,
    }
}

fn validate_lan_address(address: SocketAddr) -> io::Result<()> {
    if address.port() == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "LAN test port must be explicit",
        ));
    }
    if !is_private_lan_ip(address.ip()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "LAN test address must be an explicit private/local interface",
        ));
    }
    Ok(())
}

pub struct LoopbackControlServer {
    info: ControlServerInfo,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<io::Result<()>>>,
}

impl LoopbackControlServer {
    async fn start_bound(
        state: ControlBrowserState,
        requested: SocketAddr,
        mode: ControlAccessMode,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind(requested).await?;
        let address = listener.local_addr()?;
        match mode {
            ControlAccessMode::Loopback if !address.ip().is_loopback() => {
                return Err(io::Error::other(
                    "loopback server bound outside loopback interface",
                ));
            }
            ControlAccessMode::Lan => validate_lan_address(address)?,
            _ => {}
        }

        let (shutdown, shutdown_rx) = oneshot::channel();
        let task = tokio::spawn(async move {
            axum::serve(listener, router(state))
                .with_graceful_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await
        });

        Ok(Self {
            info: ControlServerInfo { mode, address },
            shutdown: Some(shutdown),
            task: Some(task),
        })
    }

    pub async fn start(state: ControlBrowserState) -> io::Result<Self> {
        Self::start_bound(
            state,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            ControlAccessMode::Loopback,
        )
        .await
    }

    pub async fn start_lan(state: ControlBrowserState, address: SocketAddr) -> io::Result<Self> {
        validate_lan_address(address)?;
        Self::start_bound(state, address, ControlAccessMode::Lan).await
    }

    #[must_use]
    pub const fn info(&self) -> ControlServerInfo {
        self.info
    }

    #[must_use]
    pub const fn address(&self) -> SocketAddr {
        self.info.address
    }

    pub async fn shutdown(mut self) -> io::Result<()> {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(task) = self.task.take() {
            task.await.map_err(io::Error::other)??;
        }
        Ok(())
    }
}

impl Drop for LoopbackControlServer {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cargo_dispatch_contracts::{
        TripNavigationTarget, TripPackageHeader, TripPlanningBasis, TripPointKind, TripRoutePoint,
        TripVersion,
    };
    use cargo_dispatch_domain::{OperatorId, TripId, WorkingRouteId};
    use cargo_dispatch_geo::{TollPreference, VehicleRoutingProfile};
    use cargo_dispatch_planner::PlannerTripExportDraft;
    use cargo_dispatch_trip_files::{DocumentStoreDraft, TripFolder, export_package};
    use serde_json::Value;
    use std::{fs, net::Ipv6Addr, path::Path};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        sync::Notify,
    };

    fn routing_profile() -> VehicleRoutingProfile {
        VehicleRoutingProfile {
            height_m: None,
            width_m: Some(2.45),
            length_m: Some(12.0),
            gross_weight_t: Some(18.0),
            axle_load_t: None,
            axle_count: Some(2),
            hazmat: false,
            hgv: true,
            exclude_unpaved: true,
            prefer_truck_routes: true,
            toll_preference: TollPreference::Allow,
            max_speed_kmh: None,
        }
    }

    fn create_trip(
        root: &Path,
        name: &str,
        trip_byte: u8,
        first_point_byte: u8,
    ) -> io::Result<(TripId, Vec<TripRoutePoint>, TripFolder)> {
        let package = root.join(format!("{name}.zip"));
        let folder = root.join(name);
        let trip_id = TripId::from_bytes([trip_byte; 16]).expect("synthetic trip id");
        let route: Vec<_> = (0..3_u8)
            .map(|offset| TripRoutePoint {
                point_id: PointId::from_bytes([first_point_byte + offset; 16])
                    .expect("synthetic point id"),
                sequence: u32::from(offset) + 1,
                kind: TripPointKind::Load,
                title: format!("Synthetic point {}", offset + 1),
                navigation: Some(TripNavigationTarget {
                    latitude_e7: 498_393_000 + i32::from(offset) * 1_000,
                    longitude_e7: 240_296_000 + i32::from(offset) * 1_000,
                    address: Some(format!("Synthetic address {}", offset + 1)),
                }),
            })
            .collect();
        let draft = PlannerTripExportDraft {
            header: TripPackageHeader::new(trip_id, TripVersion::new(1).expect("version"), None)
                .expect("header"),
            working_route_id: WorkingRouteId::from_bytes([trip_byte + 1; 16]).expect("route id"),
            working_route_revision: 1,
            created_at_unix_ms: 1,
            created_by: OperatorId::from_bytes([trip_byte + 2; 16]).expect("operator"),
            ordered_point_ids: route.iter().map(|point| point.point_id).collect(),
            planning_basis: Some(TripPlanningBasis {
                route_estimate: None,
                vehicle_type: "synthetic truck".to_owned(),
                cargos: Vec::new(),
            }),
            routing_profile: Some(routing_profile()),
            route_geometry: None,
        };
        export_package(&package, &draft, &route)?;
        let folder = TripFolder::import(&folder, &package)?;
        Ok((trip_id, route, folder))
    }

    #[derive(Clone)]
    struct MockValhalla {
        requests: Arc<Mutex<Vec<Value>>>,
        block_route: bool,
        route_started: Arc<Notify>,
        route_release: Arc<Notify>,
    }

    async fn mock_valhalla_status() -> Json<Value> {
        Json(serde_json::json!({
            "version": "3.9.2",
            "tileset_last_modified": 1_795_550_000_u64
        }))
    }

    async fn mock_valhalla_route(
        State(mock): State<MockValhalla>,
        Json(payload): Json<Value>,
    ) -> Json<Value> {
        mock.requests.lock().expect("request log").push(payload);
        if mock.block_route {
            mock.route_started.notify_one();
            mock.route_release.notified().await;
        }
        Json(serde_json::json!({
            "trip": {
                "summary": {"length": 2.75, "time": 240.0},
                "legs": [
                    {"shape": "gk}`~A_ysyl@gfF_oK"},
                    {"shape": "orda~A_i`zl@wvInnT"}
                ]
            }
        }))
    }

    async fn spawn_mock_valhalla(
        block_route: bool,
    ) -> io::Result<(String, MockValhalla, JoinHandle<()>)> {
        let mock = MockValhalla {
            requests: Arc::new(Mutex::new(Vec::new())),
            block_route,
            route_started: Arc::new(Notify::new()),
            route_release: Arc::new(Notify::new()),
        };
        let app = Router::new()
            .route("/status", get(mock_valhalla_status))
            .route("/route", post(mock_valhalla_route))
            .with_state(mock.clone());
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let address = listener.local_addr()?;
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("mock Valhalla");
        });
        Ok((format!("http://{address}/"), mock, task))
    }

    fn response_parts(response: Vec<u8>) -> io::Result<(u16, String, Vec<u8>)> {
        let split = response
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid HTTP response"))?;
        let headers = String::from_utf8(response[..split].to_vec())
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let status = headers
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|value| value.parse::<u16>().ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing HTTP status"))?;
        Ok((status, headers, response[split + 4..].to_vec()))
    }

    async fn http_request(
        address: SocketAddr,
        method: &str,
        path: &str,
        headers: &[(&str, String)],
        body: &[u8],
    ) -> io::Result<(u16, String, Vec<u8>)> {
        let mut stream = tokio::net::TcpStream::connect(address).await?;
        let has_content_length = headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-length"));
        let mut request =
            format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n");
        if !has_content_length {
            request.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        for (name, value) in headers {
            request.push_str(name);
            request.push_str(": ");
            request.push_str(value);
            request.push_str("\r\n");
        }
        request.push_str("\r\n");
        stream.write_all(request.as_bytes()).await?;
        stream.write_all(body).await?;
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await?;
        response_parts(response)
    }

    async fn get_json<T: for<'de> Deserialize<'de>>(
        address: SocketAddr,
        path: &str,
    ) -> io::Result<T> {
        let (status, _, body) = http_request(address, "GET", path, &[], &[]).await?;
        if status != 200 {
            return Err(io::Error::other(format!("unexpected HTTP {status}")));
        }
        serde_json::from_slice(&body)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }

    #[test]
    fn lan_addresses_put_the_local_network_first() {
        let vpn = Ipv4Addr::new(10, 8, 0, 2);
        let wifi = Ipv4Addr::new(192, 168, 1, 25);
        let virtual_adapter = Ipv4Addr::new(192, 168, 56, 1);
        assert_eq!(
            rank_lan_addresses(Some(vpn), &[virtual_adapter, wifi]),
            [wifi, vpn, virtual_adapter]
        );
        assert_eq!(
            rank_lan_addresses(Some(wifi), &[virtual_adapter, wifi]),
            [wifi, virtual_adapter]
        );
        let public = Ipv4Addr::new(203, 0, 113, 5);
        assert!(rank_lan_addresses(Some(public), &[Ipv4Addr::LOCALHOST]).is_empty());
        for found in local_lan_addresses() {
            assert!(is_private_lan_ip(IpAddr::V4(found)));
        }
    }

    #[tokio::test]
    async fn live_reorder_uses_new_point_order_and_persists_geometry() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let folder_path = tmp.path().join("reroute-trip");
        let (trip_id, route, folder) = create_trip(tmp.path(), "reroute-trip", 60, 70)?;
        let state = ControlBrowserState::new();
        state
            .register_trip("reroute-trip-token-0001", folder)
            .expect("register trip");
        state.set_session_active_routing_profile(
            "reroute-trip-token-0001",
            Some(routing_profile()),
        )?;

        let (base_url, mock, server) = spawn_mock_valhalla(false).await?;
        state
            .configure_valhalla(
                ValhallaRuntimeConfig::new(
                    &base_url,
                    "fixture-europe-2026-11",
                    std::time::Duration::from_millis(250),
                    std::time::Duration::from_secs(2),
                )
                .expect("Valhalla config"),
            )
            .expect("configure Valhalla");

        let outcome = state
            .reorder_session_route_live(
                "reroute-trip-token-0001",
                0,
                &[route[2].point_id, route[0].point_id, route[1].point_id],
            )
            .await?;
        assert_eq!(outcome.status, LiveRerouteStatus::Updated);
        assert_eq!(outcome.snapshot.local_route_revision, 1);
        let geometry = outcome
            .snapshot
            .road_geometry
            .as_ref()
            .expect("live geometry");
        assert_eq!(geometry.routing.engine, "valhalla");
        assert_eq!(geometry.routing.map_dataset_id, "fixture-europe-2026-11");
        assert!(geometry.points.len() >= 2);

        let requests = mock.requests.lock().expect("request log");
        assert_eq!(requests.len(), 1);
        let locations = requests[0]["locations"].as_array().expect("locations");
        assert_eq!(locations.len(), 3);
        assert_eq!(locations[0]["lat"], serde_json::json!(49.8395));
        assert_eq!(locations[0]["lon"], serde_json::json!(24.0298));
        let truck = &requests[0]["costing_options"]["truck"];
        assert!(truck.get("height").is_none());
        assert_eq!(truck["width"], serde_json::json!(2.45));
        drop(requests);

        let recovered = TripFolder::open(&folder_path, trip_id)?;
        assert!(recovered.state().route_geometry.is_some());
        assert_eq!(recovered.state().local_route_revision, 1);

        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn stored_unsupported_max_speed_keeps_reorder_and_never_reaches_valhalla()
    -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let (_trip_id, route, folder) = create_trip(tmp.path(), "speed-trip", 96, 100)?;
        let state = ControlBrowserState::new();
        let token = "unsupported-speed-token-0001";
        state.register_trip(token, folder).expect("register trip");

        let mut profile = routing_profile();
        profile.max_speed_kmh = Some(300.0);
        state.set_session_active_routing_profile(token, Some(profile))?;

        let (base_url, mock, server) = spawn_mock_valhalla(false).await?;
        state
            .configure_valhalla(
                ValhallaRuntimeConfig::new(
                    &base_url,
                    "fixture-europe-2026-11",
                    std::time::Duration::from_millis(250),
                    std::time::Duration::from_secs(2),
                )
                .expect("Valhalla config"),
            )
            .expect("configure Valhalla");

        let order = [route[2].point_id, route[0].point_id, route[1].point_id];
        let outcome = state.reorder_session_route_live(token, 0, &order).await?;
        assert_eq!(
            outcome.status,
            LiveRerouteStatus::RouteStatus(NormalizedStatus::InvalidProfile)
        );
        assert_eq!(outcome.snapshot.local_route_revision, 1);
        assert!(outcome.snapshot.road_geometry.is_none());
        assert!(mock.requests.lock().expect("request log").is_empty());

        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn routing_context_change_recalculates_same_order_without_revision_change()
    -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let (trip_id, _route, folder) = create_trip(tmp.path(), "context-recalc-trip", 66, 76)?;
        let state = ControlBrowserState::new();
        let token = "context-recalc-token-0001";
        state.register_trip(token, folder).expect("register trip");

        let mut profile = routing_profile();
        profile.gross_weight_t = Some(26.0);
        state.set_session_active_routing_profile(token, Some(profile.clone()))?;

        let (base_url, mock, server) = spawn_mock_valhalla(false).await?;
        state
            .configure_valhalla(
                ValhallaRuntimeConfig::new(
                    &base_url,
                    "fixture-europe-2026-11",
                    std::time::Duration::from_millis(250),
                    std::time::Duration::from_secs(2),
                )
                .expect("Valhalla config"),
            )
            .expect("configure Valhalla");

        let outcome = state.recalculate_session_route_live(token).await?;
        assert_eq!(outcome.status, LiveRerouteStatus::Updated);
        assert_eq!(outcome.snapshot.local_route_revision, 0);
        let geometry = outcome
            .snapshot
            .road_geometry
            .expect("recalculated geometry");
        assert_eq!(
            geometry.routing.profile_fingerprint,
            profile.profile_fingerprint()
        );

        let requests = mock.requests.lock().expect("request log");
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0]["costing_options"]["truck"]["weight"],
            serde_json::json!(26.0)
        );
        drop(requests);

        let recovered = TripFolder::open(&tmp.path().join("context-recalc-trip"), trip_id)?;
        assert_eq!(recovered.state().local_route_revision, 0);
        assert!(recovered.state().route_geometry.is_some());

        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn delayed_reroute_cannot_overwrite_newer_control_order() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let folder_path = tmp.path().join("stale-reroute-trip");
        let (trip_id, route, folder) = create_trip(tmp.path(), "stale-reroute-trip", 80, 90)?;
        let state = ControlBrowserState::new();
        let token = "stale-reroute-token-0001";
        state.register_trip(token, folder).expect("register trip");
        state.set_session_active_routing_profile(token, Some(routing_profile()))?;

        let (base_url, mock, server) = spawn_mock_valhalla(true).await?;
        state
            .configure_valhalla(
                ValhallaRuntimeConfig::new(
                    &base_url,
                    "fixture-europe-2026-11",
                    std::time::Duration::from_millis(250),
                    std::time::Duration::from_secs(2),
                )
                .expect("Valhalla config"),
            )
            .expect("configure Valhalla");

        let running_state = state.clone();
        let first_order = vec![route[2].point_id, route[0].point_id, route[1].point_id];
        let running = tokio::spawn(async move {
            running_state
                .reorder_session_route_live(token, 0, &first_order)
                .await
        });

        mock.route_started.notified().await;
        let second = state.reorder_session_route(
            token,
            1,
            &[route[0].point_id, route[1].point_id, route[2].point_id],
        )?;
        assert_eq!(second.local_route_revision, 2);
        assert!(second.road_geometry.is_none());

        mock.route_release.notify_one();
        let first = running.await.expect("reroute task")?;
        assert_eq!(first.status, LiveRerouteStatus::StaleTripState);
        assert_eq!(first.snapshot.local_route_revision, 2);
        assert!(first.snapshot.road_geometry.is_none());

        let recovered = TripFolder::open(&folder_path, trip_id)?;
        assert_eq!(recovered.state().local_route_revision, 2);
        assert!(recovered.state().route_geometry.is_none());

        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn delayed_reroute_cannot_overwrite_changed_routing_context() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let folder_path = tmp.path().join("stale-context-trip");
        let (trip_id, route, folder) = create_trip(tmp.path(), "stale-context-trip", 100, 110)?;
        let state = ControlBrowserState::new();
        let token = "stale-context-token-0001";
        let initial_profile = routing_profile();
        state.register_trip(token, folder).expect("register trip");
        state.set_session_active_routing_profile(token, Some(initial_profile.clone()))?;

        let (base_url, mock, server) = spawn_mock_valhalla(true).await?;
        state
            .configure_valhalla(
                ValhallaRuntimeConfig::new(
                    &base_url,
                    "fixture-europe-2026-11",
                    std::time::Duration::from_millis(250),
                    std::time::Duration::from_secs(2),
                )
                .expect("Valhalla config"),
            )
            .expect("configure Valhalla");

        let running_state = state.clone();
        let order = vec![route[2].point_id, route[0].point_id, route[1].point_id];
        let running = tokio::spawn(async move {
            running_state
                .reorder_session_route_live(token, 0, &order)
                .await
        });

        mock.route_started.notified().await;
        let mut changed_profile = initial_profile;
        changed_profile.gross_weight_t = Some(26.0);
        state.set_session_active_routing_profile(token, Some(changed_profile.clone()))?;
        assert_eq!(
            state.session_active_routing_profile(token)?,
            Some(changed_profile)
        );
        assert!(state.session_snapshot(token)?.road_geometry.is_none());

        mock.route_release.notify_one();
        let outcome = running.await.expect("reroute task")?;
        assert_eq!(outcome.status, LiveRerouteStatus::StaleRoutingContext);
        assert!(outcome.snapshot.road_geometry.is_none());

        let recovered = TripFolder::open(&folder_path, trip_id)?;
        assert!(recovered.state().route_geometry.is_none());
        assert_eq!(
            recovered.active_routing_profile(),
            state.session_active_routing_profile(token)?.as_ref()
        );

        server.abort();
        Ok(())
    }

    #[test]
    fn driver_page_declares_phone_tablet_and_wide_layouts() {
        // Every text the script asks for exists, failures are shown in the driver's
        // language, and a stop is marked done only after a confirmation.
        let catalog = &DRIVER_HTML[DRIVER_HTML.find("const I18N = {").expect("catalog")..];
        let ukrainian = &catalog[..catalog.find("  en: {").expect("english block")];
        for (at, _) in DRIVER_HTML.match_indices("t(\"") {
            let before = DRIVER_HTML[..at].chars().next_back();
            if before.is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_') {
                continue; // another function whose name ends with "t"
            }
            let call = &DRIVER_HTML[at + 3..];
            let key = &call[..call.find('"').expect("closing quote")];
            assert!(
                ukrainian.contains(&format!(" {key}:\"")),
                "missing text: {key}"
            );
        }
        assert!(DRIVER_HTML.contains("confirm(t(\"confirmDone\")"));
        assert!(DRIVER_HTML.contains("problemText(error)"));
        assert!(!DRIVER_HTML.contains("error.message"));
        assert!(DRIVER_HTML.contains("id=\"mapSection\""));
        assert!(DRIVER_HTML.contains("id=\"tripMap\""));
        assert!(DRIVER_HTML.contains("tile.openstreetmap.org"));
        assert!(DRIVER_HTML.contains("© OpenStreetMap contributors"));
        assert!(DRIVER_HTML.contains("strict-origin-when-cross-origin"));
        assert!(!DRIVER_HTML.contains("referrerPolicy = \"no-referrer\""));
        assert!(DRIVER_HTML.contains("id=\"routeSection\""));
        assert!(DRIVER_HTML.contains("id=\"filesSection\""));
        assert!(DRIVER_HTML.contains("id=\"fileLabel\""));
        assert!(DRIVER_HTML.contains("id=\"cameraLabel\""));
        assert!(DRIVER_HTML.contains("id=\"languageSelect\""));
        assert!(!DRIVER_HTML.contains("<html lang=\"uk\">"));
        for locale in ["uk", "en", "de", "fr", "es", "ko", "ja", "zh-Hans"] {
            assert!(
                DRIVER_HTML.contains(&format!("{locale}: {{"))
                    || DRIVER_HTML.contains(&format!("\"{locale}\": {{")),
                "Driver Browser locale missing: {locale}"
            );
        }
        assert!(DRIVER_HTML.contains("id=\"locationSection\""));
        assert!(DRIVER_HTML.contains("@media (min-width:700px) and (max-width:1099px)"));
        assert!(DRIVER_HTML.contains("@media (max-width:699px)"));
        assert!(DRIVER_HTML.contains("grid-template-columns:minmax(0,2fr) minmax(320px,1fr)"));
        assert!(!DRIVER_HTML.contains("max-width:760px"));
        assert!(DRIVER_HTML.contains("/route/order"));
        assert!(DRIVER_HTML.contains("/documents/"));
        assert!(DRIVER_HTML.contains("/location"));
    }

    #[test]
    fn lan_mode_requires_explicit_private_address_and_port() {
        assert!(validate_lan_address("192.168.1.25:8080".parse().unwrap()).is_ok());
        assert!(validate_lan_address("10.10.1.5:9090".parse().unwrap()).is_ok());
        assert!(validate_lan_address("[fd00::10]:8080".parse().unwrap()).is_ok());
        assert!(validate_lan_address("0.0.0.0:8080".parse().unwrap()).is_err());
        assert!(validate_lan_address("127.0.0.1:8080".parse().unwrap()).is_err());
        assert!(validate_lan_address("8.8.8.8:8080".parse().unwrap()).is_err());
        assert!(validate_lan_address("192.168.1.25:0".parse().unwrap()).is_err());
        assert!(!is_private_lan_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)));
    }

    #[tokio::test]
    async fn browser_exchanges_route_location_and_binary_files_with_control() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let folder_a_path = tmp.path().join("trip-a");
        let folder_b_path = tmp.path().join("trip-b");
        let (trip_a, route_a, mut folder_a) = create_trip(tmp.path(), "trip-a", 10, 20)?;
        let (trip_b, route_b, folder_b) = create_trip(tmp.path(), "trip-b", 30, 40)?;

        let operator_file = tmp.path().join("operator-ttn.pdf");
        fs::write(&operator_file, b"synthetic operator pdf")?;
        let operator_document = DocumentId::from_bytes([80; 16]).unwrap();
        folder_a.store_document(
            DocumentStoreDraft {
                document_id: operator_document,
                direction: DocumentDirection::FromOperator,
                original_name: "TTN-test.pdf".to_owned(),
                mime_type: "application/pdf".to_owned(),
                created_at_unix_ms: 100,
                point_id: Some(route_a[0].point_id),
            },
            &operator_file,
        )?;

        let state = ControlBrowserState::new();
        state
            .register_trip("trip-a-token-0001", folder_a)
            .expect("register trip A");
        state
            .register_trip("trip-b-token-0002", folder_b)
            .expect("register trip B");

        let server = LoopbackControlServer::start(state.clone()).await?;
        assert_eq!(server.info().mode, ControlAccessMode::Loopback);
        assert_eq!(server.address().ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));

        let (status, _, page) = http_request(
            server.address(),
            "GET",
            "/driver/trip-a-token-0001",
            &[],
            &[],
        )
        .await?;
        assert_eq!(status, 200);
        let page = String::from_utf8_lossy(&page);
        assert!(page.contains("id=\"languageSelect\""));
        assert!(page.contains("id=\"sendFile\""));

        let mut trip: DriverTripSnapshot =
            get_json(server.address(), "/api/trip/trip-a-token-0001").await?;
        assert_eq!(trip.documents.len(), 1);
        assert!(trip.latest_location.is_none());

        let order_body = serde_json::to_vec(&serde_json::json!({
            "based_on_revision": trip.local_route_revision,
            "open_point_ids": [
                id_hex(route_a[2].point_id.as_bytes()),
                id_hex(route_a[0].point_id.as_bytes()),
                id_hex(route_a[1].point_id.as_bytes())
            ]
        }))?;
        let (status, _, _) = http_request(
            server.address(),
            "POST",
            "/api/trip/trip-a-token-0001/route/order",
            &[("Content-Type", "application/json".to_owned())],
            &order_body,
        )
        .await?;
        assert_eq!(status, 200);

        trip = get_json(server.address(), "/api/trip/trip-a-token-0001").await?;
        assert_eq!(
            trip.points[0].point_id,
            id_hex(route_a[2].point_id.as_bytes())
        );
        let navigation = trip.points[0]
            .navigation
            .as_ref()
            .expect("navigation target delivered");
        assert_eq!(navigation.address.as_deref(), Some("Synthetic address 3"));
        assert!((navigation.latitude - 49.8395).abs() < 0.000001);
        assert!((navigation.longitude - 24.0298).abs() < 0.000001);

        {
            let shared = state
                .trip("trip-a-token-0001")
                .map_err(|status| io::Error::other(format!("state error {status}")))?
                .expect("trip session");
            let mut control = shared
                .lock()
                .map_err(|_| io::Error::other("trip lock poisoned"))?;
            let shown = control.state();
            let mut operator_route = shown.route_points.clone();
            operator_route[0].title = "Operator updated point".to_owned();
            control.edit(&shown, &operator_route)?;
        }
        trip = get_json(server.address(), "/api/trip/trip-a-token-0001").await?;
        assert_eq!(trip.points[0].title, "Operator updated point");

        let location_body = serde_json::to_vec(&serde_json::json!({
            "latitude": 49.8393,
            "longitude": 24.0296,
            "accuracy_m": 8.5,
            "observed_at_unix_ms": 1_795_550_000_000_u64
        }))?;
        let (status, _, _) = http_request(
            server.address(),
            "POST",
            "/api/trip/trip-a-token-0001/location",
            &[("Content-Type", "application/json".to_owned())],
            &location_body,
        )
        .await?;
        assert_eq!(status, 200);

        let driver_document = DocumentId::from_bytes([81; 16]).unwrap();
        let driver_document_hex = id_hex(driver_document.as_bytes());
        let video_bytes = b"synthetic-driver-video-bytes";
        let upload_path = format!("/api/trip/trip-a-token-0001/documents/{driver_document_hex}");
        let upload_headers = [
            ("Content-Type", "video/mp4".to_owned()),
            ("X-File-Name", "driver-video.mp4".to_owned()),
            ("X-Created-At-Unix-Ms", "1795550000100".to_owned()),
            ("X-Point-Id", id_hex(route_a[2].point_id.as_bytes())),
        ];
        let (status, _, _) = http_request(
            server.address(),
            "POST",
            &upload_path,
            &upload_headers,
            video_bytes,
        )
        .await?;
        assert_eq!(status, 200);

        let (status, _, _) = http_request(
            server.address(),
            "POST",
            &upload_path,
            &upload_headers,
            video_bytes,
        )
        .await?;
        assert_eq!(status, 200);

        let different = b"different bytes for same document id";
        let (status, _, _) = http_request(
            server.address(),
            "POST",
            &upload_path,
            &upload_headers,
            different,
        )
        .await?;
        assert_eq!(status, 409);

        let photo_document = DocumentId::from_bytes([82; 16]).unwrap();
        let photo_document_hex = id_hex(photo_document.as_bytes());
        let photo_path = format!("/api/trip/trip-a-token-0001/documents/{photo_document_hex}");
        let photo_bytes = b"synthetic-driver-photo-bytes";
        let photo_headers = [
            ("Content-Type", "image/jpeg".to_owned()),
            ("X-File-Name", "driver-photo.jpg".to_owned()),
            ("X-Created-At-Unix-Ms", "1795550000200".to_owned()),
            ("X-Point-Id", id_hex(route_a[0].point_id.as_bytes())),
        ];
        let (status, _, _) = http_request(
            server.address(),
            "POST",
            &photo_path,
            &photo_headers,
            photo_bytes,
        )
        .await?;
        assert_eq!(status, 200);

        trip = get_json(server.address(), "/api/trip/trip-a-token-0001").await?;
        assert_eq!(trip.documents.len(), 3);
        let video = trip
            .documents
            .iter()
            .find(|item| item.document_id == driver_document_hex)
            .expect("driver video listed");
        assert_eq!(video.direction, "from_driver");
        assert_eq!(video.mime_type, "video/mp4");
        assert_eq!(
            video.point_id.as_deref(),
            Some(id_hex(route_a[2].point_id.as_bytes()).as_str())
        );
        let photo = trip
            .documents
            .iter()
            .find(|item| item.document_id == photo_document_hex)
            .expect("driver photo listed");
        assert_eq!(photo.mime_type, "image/jpeg");
        assert_eq!(
            photo.point_id.as_deref(),
            Some(id_hex(route_a[0].point_id.as_bytes()).as_str())
        );
        let location = trip.latest_location.expect("location stored");
        assert!((location.latitude - 49.8393).abs() < 0.000001);
        assert!((location.longitude - 24.0296).abs() < 0.000001);

        let operator_download = format!(
            "/api/trip/trip-a-token-0001/documents/{}",
            id_hex(operator_document.as_bytes())
        );
        let (status, headers, body) =
            http_request(server.address(), "GET", &operator_download, &[], &[]).await?;
        assert_eq!(status, 200);
        assert!(headers.contains("application/pdf"));
        assert_eq!(body, b"synthetic operator pdf");

        let (status, headers, body) =
            http_request(server.address(), "GET", &upload_path, &[], &[]).await?;
        assert_eq!(status, 200);
        assert!(headers.contains("video/mp4"));
        assert_eq!(body, video_bytes);

        let (status, headers, body) =
            http_request(server.address(), "GET", &photo_path, &[], &[]).await?;
        assert_eq!(status, 200);
        assert!(headers.contains("image/jpeg"));
        assert_eq!(body, photo_bytes);

        let wrong_trip_download =
            format!("/api/trip/trip-b-token-0002/documents/{driver_document_hex}");
        let (status, _, _) =
            http_request(server.address(), "GET", &wrong_trip_download, &[], &[]).await?;
        assert_eq!(status, 404);

        let trip_b_snapshot: DriverTripSnapshot =
            get_json(server.address(), "/api/trip/trip-b-token-0002").await?;
        assert!(trip_b_snapshot.documents.is_empty());
        assert!(trip_b_snapshot.latest_location.is_none());
        assert_eq!(
            trip_b_snapshot.points[0].point_id,
            id_hex(route_b[0].point_id.as_bytes())
        );

        server.shutdown().await?;
        drop(state);

        let recovered_a = TripFolder::open(&folder_a_path, trip_a)?;
        assert_eq!(
            recovered_a.state().route_points[0].point_id,
            route_a[2].point_id
        );
        assert_eq!(
            recovered_a
                .latest_location()
                .expect("durable location")
                .latitude_e7,
            498_393_000
        );
        assert_eq!(recovered_a.documents().len(), 3);
        let (_, stored_video) = recovered_a.verified_document_path(driver_document)?;
        assert_eq!(fs::read(stored_video)?, video_bytes);
        let (_, stored_photo) = recovered_a.verified_document_path(photo_document)?;
        assert_eq!(fs::read(stored_photo)?, photo_bytes);

        let recovered_b = TripFolder::open(&folder_b_path, trip_b)?;
        assert!(recovered_b.documents().is_empty());
        assert!(recovered_b.latest_location().is_none());
        assert_eq!(
            recovered_b.state().route_points[0].point_id,
            route_b[0].point_id
        );

        Ok(())
    }

    #[tokio::test]
    async fn browser_boundary_rejects_invalid_session_stale_route_and_bad_input() -> io::Result<()>
    {
        let tmp = tempfile::tempdir()?;
        let folder_path = tmp.path().join("guard-trip");
        let (trip, route, folder) = create_trip(tmp.path(), "guard-trip", 90, 100)?;

        let state = ControlBrowserState::new();
        assert_eq!(
            state.register_trip("short", folder),
            Err(SessionRegistrationError::InvalidToken)
        );
        let folder = TripFolder::open(&folder_path, trip)?;
        state
            .register_trip("guard-trip-token-0001", folder)
            .expect("valid session");

        let (_, _, duplicate) = create_trip(tmp.path(), "duplicate-trip", 110, 120)?;
        assert_eq!(
            state.register_trip("guard-trip-token-0001", duplicate),
            Err(SessionRegistrationError::DuplicateToken)
        );

        let server = LoopbackControlServer::start(state.clone()).await?;
        let (status, _, _) = http_request(
            server.address(),
            "GET",
            "/api/trip/wrong-token-0000",
            &[],
            &[],
        )
        .await?;
        assert_eq!(status, 404);

        let before: DriverTripSnapshot =
            get_json(server.address(), "/api/trip/guard-trip-token-0001").await?;
        let stale_order = serde_json::to_vec(&serde_json::json!({
            "based_on_revision": before.local_route_revision + 1,
            "open_point_ids": before
                .points
                .iter()
                .filter(|point| !point.completed)
                .map(|point| point.point_id.clone())
                .collect::<Vec<_>>()
        }))?;
        let (status, _, _) = http_request(
            server.address(),
            "POST",
            "/api/trip/guard-trip-token-0001/route/order",
            &[("Content-Type", "application/json".to_owned())],
            &stale_order,
        )
        .await?;
        assert_eq!(status, 409);

        let invalid_location = serde_json::to_vec(&serde_json::json!({
            "latitude": 95.0,
            "longitude": 24.0,
            "accuracy_m": 5.0,
            "observed_at_unix_ms": 1_u64
        }))?;
        let (status, _, _) = http_request(
            server.address(),
            "POST",
            "/api/trip/guard-trip-token-0001/location",
            &[("Content-Type", "application/json".to_owned())],
            &invalid_location,
        )
        .await?;
        assert_eq!(status, 400);

        let current_location = serde_json::to_vec(&serde_json::json!({
            "latitude": 49.8393,
            "longitude": 24.0296,
            "accuracy_m": 5.0,
            "observed_at_unix_ms": 100_u64
        }))?;
        let (status, _, _) = http_request(
            server.address(),
            "POST",
            "/api/trip/guard-trip-token-0001/location",
            &[("Content-Type", "application/json".to_owned())],
            &current_location,
        )
        .await?;
        assert_eq!(status, 200);

        let stale_location = serde_json::to_vec(&serde_json::json!({
            "latitude": 49.8400,
            "longitude": 24.0300,
            "accuracy_m": 6.0,
            "observed_at_unix_ms": 99_u64
        }))?;
        let (status, _, _) = http_request(
            server.address(),
            "POST",
            "/api/trip/guard-trip-token-0001/location",
            &[("Content-Type", "application/json".to_owned())],
            &stale_location,
        )
        .await?;
        assert_eq!(status, 409);

        let oversized_document = DocumentId::from_bytes([140; 16]).unwrap();
        let oversized_path = format!(
            "/api/trip/guard-trip-token-0001/documents/{}",
            id_hex(oversized_document.as_bytes())
        );
        let oversized_headers = [
            ("Content-Type", "video/mp4".to_owned()),
            ("X-File-Name", "too-large.mp4".to_owned()),
            ("X-Created-At-Unix-Ms", "2".to_owned()),
            ("Content-Length", (MAX_UPLOAD_BYTES + 1).to_string()),
        ];
        let (status, _, _) = http_request(
            server.address(),
            "POST",
            &oversized_path,
            &oversized_headers,
            &[],
        )
        .await?;
        assert_eq!(status, 413);

        let after: DriverTripSnapshot =
            get_json(server.address(), "/api/trip/guard-trip-token-0001").await?;
        assert_eq!(after.points, before.points);
        assert_eq!(after.local_route_revision, before.local_route_revision);
        let location = after.latest_location.expect("newest location preserved");
        assert_eq!(location.observed_at_unix_ms, 100);
        assert!((location.latitude - 49.8393).abs() < 0.000001);
        assert!((location.longitude - 24.0296).abs() < 0.000001);
        assert!(
            after
                .documents
                .iter()
                .all(|document| document.document_id != id_hex(oversized_document.as_bytes()))
        );

        server.shutdown().await?;
        drop(state);
        let recovered = TripFolder::open(&folder_path, trip)?;
        assert_eq!(
            recovered.state().route_points[0].point_id,
            route[0].point_id
        );
        assert_eq!(
            recovered
                .latest_location()
                .expect("newest durable location")
                .observed_at_unix_ms,
            100
        );
        assert!(recovered.document(oversized_document).is_none());
        Ok(())
    }

    #[tokio::test]
    async fn files_travel_in_parts_and_survive_a_restart() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let (trip_id, route, first) = create_trip(tmp.path(), "parts-trip", 71, 72)?;
        drop(first);
        let folder = tmp.path().join("parts-trip");
        let content: Vec<u8> = (0..3_000_u32).map(|value| (value % 251) as u8).collect();
        let document = id_hex(DocumentId::from_bytes([83; 16]).unwrap().as_bytes());
        let path = format!("/api/trip/parts-token-0001/uploads/{document}");
        let headers = [
            ("Content-Type", "video/mp4".to_owned()),
            ("X-File-Name", "long-video.mp4".to_owned()),
            ("X-Created-At-Unix-Ms", "1795550000300".to_owned()),
            ("X-Point-Id", id_hex(route[0].point_id.as_bytes())),
        ];

        let state = ControlBrowserState::new();
        state
            .register_trip("parts-token-0001", TripFolder::open(&folder, trip_id)?)
            .expect("register the trip");
        let server = LoopbackControlServer::start(state).await?;
        let held: DriverUploadSnapshot = get_json(server.address(), &path).await?;
        assert_eq!((held.received, held.complete), (0, false));
        let first = format!("{path}?offset=0&total=3000");
        let (status, _, _) =
            http_request(server.address(), "POST", &first, &headers, &content[..1000]).await?;
        assert_eq!(status, 200);
        let (status, _, _) = http_request(
            server.address(),
            "POST",
            &format!("{path}?offset=2000&total=3000"),
            &headers,
            &content[2000..],
        )
        .await?;
        assert_eq!(status, 409, "a gap is refused");
        server.shutdown().await?;

        // Control starts again: the received part is still there.
        let state = ControlBrowserState::new();
        state
            .register_trip("parts-token-0001", TripFolder::open(&folder, trip_id)?)
            .expect("register the trip");
        let server = LoopbackControlServer::start(state).await?;
        let held: DriverUploadSnapshot = get_json(server.address(), &path).await?;
        assert_eq!((held.received, held.complete), (1000, false));
        let before: DriverTripSnapshot =
            get_json(server.address(), "/api/trip/parts-token-0001").await?;
        assert!(before.documents.is_empty());
        let (status, _, _) = http_request(
            server.address(),
            "POST",
            &format!(
                "{path}?offset=1000&total=3000&part_sha256={}",
                "0".repeat(64)
            ),
            &headers,
            &content[1000..2000],
        )
        .await?;
        assert_eq!(status, 400, "a damaged part is refused");
        for offset in [1000_usize, 2000, 2000] {
            let (status, _, _) = http_request(
                server.address(),
                "POST",
                &format!("{path}?offset={offset}&total=3000"),
                &headers,
                &content[offset..offset + 1000],
            )
            .await?;
            assert_eq!(status, 200);
        }
        let held: DriverUploadSnapshot = get_json(server.address(), &path).await?;
        assert!(held.complete);

        let after: DriverTripSnapshot =
            get_json(server.address(), "/api/trip/parts-token-0001").await?;
        assert_eq!(after.documents.len(), 1);
        assert_eq!(Some(&after.documents[0].sha256), held.sha256.as_ref());
        let download = format!("/api/trip/parts-token-0001/documents/{document}");
        let mut received = Vec::new();
        while received.len() < content.len() {
            let (status, _, part) = http_request(
                server.address(),
                "GET",
                &format!("{download}?offset={}&length=1200", received.len()),
                &[],
                &[],
            )
            .await?;
            assert_eq!(status, 206);
            received.extend(part);
        }
        assert_eq!(received, content);
        let (status, _, _) = http_request(
            server.address(),
            "GET",
            &format!("{download}?offset=3000&length=1"),
            &[],
            &[],
        )
        .await?;
        assert_eq!(status, 416);
        let (status, _, whole) = http_request(server.address(), "GET", &download, &[], &[]).await?;
        assert_eq!((status, whole), (200, content));
        server.shutdown().await?;
        assert_eq!(TripFolder::open(&folder, trip_id)?.documents().len(), 1);
        Ok(())
    }
}
