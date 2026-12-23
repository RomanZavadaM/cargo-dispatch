import CoreLocation
import Foundation

@MainActor
final class BackgroundTrackingController: NSObject, ObservableObject, @preconcurrency CLLocationManagerDelegate {
    @Published private(set) var isTracking = false

    private let manager = CLLocationManager()
    private var pendingStart = false
    private var onUpdate: ((LocationUpdate) -> Void)?
    private var onFailure: (() -> Void)?
    private var lastRecordedAt: UInt64?
    /// The newest position that came too early. It is recorded when its time
    /// comes, so the place where the vehicle stopped is not lost.
    private var held: LocationUpdate?
    private var heldDelivery: Task<Void, Never>?

    override init() {
        super.init()
        manager.delegate = self
        manager.desiredAccuracy = kCLLocationAccuracyBest
        manager.distanceFilter = 25
        manager.activityType = .automotiveNavigation
        manager.pausesLocationUpdatesAutomatically = false
        manager.showsBackgroundLocationIndicator = true
    }

    func start(
        onUpdate: @escaping (LocationUpdate) -> Void,
        onFailure: @escaping () -> Void
    ) {
        guard !isTracking else { return }

        self.onUpdate = onUpdate
        self.onFailure = onFailure

        switch manager.authorizationStatus {
        case .authorizedAlways, .authorizedWhenInUse:
            beginTracking()
        case .notDetermined:
            pendingStart = true
            manager.requestWhenInUseAuthorization()
        case .denied, .restricted:
            onFailure()
        @unknown default:
            onFailure()
        }
    }

    func stop() {
        pendingStart = false
        manager.stopUpdatingLocation()
        manager.allowsBackgroundLocationUpdates = false
        isTracking = false
        heldDelivery?.cancel()
        heldDelivery = nil
        held = nil
        lastRecordedAt = nil
        onUpdate = nil
        onFailure = nil
    }

    func locationManagerDidChangeAuthorization(_ manager: CLLocationManager) {
        guard pendingStart else { return }

        switch manager.authorizationStatus {
        case .authorizedAlways, .authorizedWhenInUse:
            pendingStart = false
            beginTracking()
        case .denied, .restricted:
            pendingStart = false
            onFailure?()
        case .notDetermined:
            break
        @unknown default:
            pendingStart = false
            onFailure?()
        }
    }

    func locationManager(_ manager: CLLocationManager, didUpdateLocations locations: [CLLocation]) {
        guard isTracking, let location = locations.last else { return }

        let update = LocationUpdate(
            latitude: location.coordinate.latitude,
            longitude: location.coordinate.longitude,
            accuracyM: location.horizontalAccuracy >= 0 ? location.horizontalAccuracy : nil,
            observedAtUnixMs: UInt64(max(0, location.timestamp.timeIntervalSince1970 * 1000))
        )
        let wait = TrackingInterval.waitMs(last: lastRecordedAt, next: update.observedAtUnixMs)
        if wait == 0 {
            record(update)
            return
        }
        held = update
        guard heldDelivery == nil else { return }
        heldDelivery = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(Int64(wait)))
            guard !Task.isCancelled, let self, let latest = self.held else { return }
            self.record(latest)
        }
    }

    private func record(_ update: LocationUpdate) {
        heldDelivery?.cancel()
        heldDelivery = nil
        held = nil
        lastRecordedAt = update.observedAtUnixMs
        onUpdate?(update)
    }

    func locationManager(_ manager: CLLocationManager, didFailWithError error: Error) {
        guard isTracking else { return }
        onFailure?()
    }

    private func beginTracking() {
        manager.allowsBackgroundLocationUpdates = true
        isTracking = true
        manager.startUpdatingLocation()
    }
}
