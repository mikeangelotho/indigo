import { Router, Route } from "@solidjs/router";
import { Suspense, ErrorBoundary, lazy } from "solid-js";
import Nav from "~/components/Nav";
import "./app.css";

const Home = lazy(() => import("./routes/index"));
const Nodes = lazy(() => import("./routes/nodes/index"));
const Models = lazy(() => import("./routes/models"));
const Chat = lazy(() => import("./routes/chat"));
const Connect = lazy(() => import("./routes/connect"));
const About = lazy(() => import("./routes/about"));
const Legacy = lazy(() => import("./routes/agents/index"));
const NotFound = lazy(() => import("./routes/[...404]"));

export default function App() {
  return (
    <Router
      root={(props) => (
        <>
          <Nav />
          <div class="app-content" id="main-content" tabIndex={-1}>
            <ErrorBoundary
              fallback={(error, reset) => (
                <main class="page">
                  <div class="panel empty-state">
                    <h1>This view could not load</h1>
                    <p>
                      {error instanceof Error ? error.message : String(error)}
                    </p>
                    <button class="btn-primary" onClick={reset}>
                      Try again
                    </button>
                  </div>
                </main>
              )}
            >
              <Suspense
                fallback={
                  <main class="page">
                    <div class="empty-state" role="status">
                      <span class="spinner" />
                      Loading workspace…
                    </div>
                  </main>
                }
              >
                {props.children}
              </Suspense>
            </ErrorBoundary>
          </div>
        </>
      )}
    >
      <Route path="/" component={Home} />
      <Route path="/nodes" component={Nodes} />
      <Route path="/models" component={Models} />
      <Route path="/chat" component={Chat} />
      <Route path="/connect" component={Connect} />
      <Route path="/about" component={About} />
      <Route path="/agents" component={Legacy} />
      <Route path="/agents/:id" component={Legacy} />
      <Route path="/tools" component={Legacy} />
      <Route path="*404" component={NotFound} />
    </Router>
  );
}
