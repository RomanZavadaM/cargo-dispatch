import Foundation
import Testing
@testable import DriverCore

@Test
func parsesTripSnapshotWithRoadGeometry() throws {
    let json = """
    {
      "trip_id":"41414141414141414141414141414141",
      "trip_version":1,
      "local_route_revision":0,
      "points":[{
        "point_id":"51515151515151515151515151515151",
        "sequence":1,
        "title":"Depot",
        "completed":false,
        "navigation":{"latitude":49.8393,"longitude":24.0296,"address":"Synthetic depot"}
      }],
      "road_geometry":{
        "routing":{
          "engine":"valhalla",
          "engine_version":"3.9.2",
          "map_dataset_id":"fixture",
          "profile_fingerprint":"abc"
        },
        "points":[
          {"latitude":49.8393,"longitude":24.0296},
          {"latitude":49.8430,"longitude":24.0360}
        ]
      },
      "documents":[],
      "latest_location":null
    }
    """

    let trip = try JSONDecoder().decode(DriverTrip.self, from: Data(json.utf8))
    #expect(trip.points.count == 1)
    #expect(trip.points[0].navigation?.address == "Synthetic depot")
    #expect(trip.roadGeometry?.points.count == 2)
}

@Test
func keepsARoadLineThatControlLeftOutAsKnown() throws {
    func trip(_ extra: String) throws -> DriverTrip {
        let json = """
        {"trip_id":"41","trip_version":1,"local_route_revision":0,"points":[],"documents":[]\(extra)}
        """
        return try JSONDecoder().decode(DriverTrip.self, from: Data(json.utf8))
    }
    let line = """
    ,"road_geometry":{"routing":{"engine":"gpx","engine_version":"1.1","map_dataset_id":"fixture",
    "profile_fingerprint":"imported"},"points":[{"latitude":49.8,"longitude":24.0}]}
    """
    let earlier = try trip(line + #","road_line_tag":"a1""#)
    let known = try trip(#","road_line_tag":"a1""#)
    let other = try trip(#","road_line_tag":"b2""#)
    #expect(known.withKnownLine(earlier).roadGeometry == earlier.roadGeometry)
    #expect(other.withKnownLine(earlier).roadGeometry == nil)
    #expect(try trip("").withKnownLine(earlier).roadGeometry == nil)
}
