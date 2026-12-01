#import <CoreLocation/CoreLocation.h>
#import <Foundation/Foundation.h>

@interface OXWeatherLocation : NSObject <CLLocationManagerDelegate>
@property(nonatomic, strong) CLLocation *location;
@property(nonatomic) BOOL failed;
@end

@implementation OXWeatherLocation
- (void)locationManager:(CLLocationManager *)manager didUpdateLocations:(NSArray<CLLocation *> *)locations {
    self.location = locations.lastObject;
}
- (void)locationManager:(CLLocationManager *)manager didFailWithError:(NSError *)error {
    if (error.code != kCLErrorLocationUnknown) self.failed = YES;
}
@end

// Called only by the location button, on a background thread with its own run loop.
int ox_weather_location(double *latitude, double *longitude) {
    @autoreleasepool {
        CLLocationManager *manager = [[CLLocationManager alloc] init];
        OXWeatherLocation *result = [[OXWeatherLocation alloc] init];
        manager.delegate = result;
        manager.desiredAccuracy = kCLLocationAccuracyThreeKilometers;
        [manager requestWhenInUseAuthorization];
        [manager startUpdatingLocation];
        NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:35];
        while (!result.location && !result.failed && deadline.timeIntervalSinceNow > 0) {
            [[NSRunLoop currentRunLoop] runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.1]];
        }
        [manager stopUpdatingLocation];
        if (!result.location) return 0;
        *latitude = result.location.coordinate.latitude;
        *longitude = result.location.coordinate.longitude;
        return 1;
    }
}
