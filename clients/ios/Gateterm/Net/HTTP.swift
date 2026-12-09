import Foundation

/// Bearer-authenticated JSON calls to the server's HTTP API (`/api/...`), same origin as the WebSocket.
struct ServerHTTP {
    let origin: String
    let token: String
    let session: URLSession

    init(origin: String, token: String, session: URLSession = ServerHTTP.session) {
        self.origin = origin
        self.token = token
        self.session = session
    }

    static let session: URLSession = {
        let config = URLSessionConfiguration.default
        config.timeoutIntervalForRequest = 8
        config.timeoutIntervalForResource = 30
        return URLSession(configuration: config)
    }()

    func url(_ path: String, query: [(String, String)] = []) -> URL? {
        let base = origin.hasSuffix("/") ? String(origin.dropLast()) : origin
        guard var components = URLComponents(string: base + path) else { return nil }
        if !query.isEmpty {
            components.queryItems = query.map { URLQueryItem(name: $0.0, value: $0.1) }
            // URLComponents leaves literal '+' unescaped, while form-urlencoded servers decode '+' as space.
            components.percentEncodedQuery = components.percentEncodedQuery?
                .replacingOccurrences(of: "+", with: "%2B")
        }
        return components.url
    }

    /// Returns status, Content-Type, response headers, and body; throws only on transport failure.
    func requestDetailed(
        _ path: String,
        query: [(String, String)] = [],
        method: String = "GET",
        body: Data? = nil
    ) async throws -> (status: Int, contentType: String?, headers: [AnyHashable: Any], data: Data) {
        guard let url = url(path, query: query) else { throw URLError(.badURL) }
        var request = URLRequest(url: url)
        request.httpMethod = method
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        if let body {
            request.httpBody = body
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        }
        let (data, response) = try await session.data(for: request)
        let http = response as? HTTPURLResponse
        let contentType = http?.value(forHTTPHeaderField: "Content-Type")
        return (http?.statusCode ?? 0, contentType, http?.allHeaderFields ?? [:], data)
    }

    /// Returns the status code and body; throws only on transport failure.
    func request(_ path: String, query: [(String, String)] = [], method: String = "GET", body: Data? = nil) async throws -> (Int, Data) {
        let response = try await requestDetailed(path, query: query, method: method, body: body)
        return (response.status, response.data)
    }
}
