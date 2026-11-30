var app = WebApplication.CreateBuilder(args).Build();

app.MapGet("/", () => $"hello from {Greeting.Message}");
app.MapGet("/health", () => "ok");
app.MapGet("/env/{name}", (string name) =>
    Environment.GetEnvironmentVariable(name) is { } value
        ? Results.Text(value)
        : Results.NotFound());

app.Run();

static class Greeting
{
    public const string Message = "aspnet-min";
}
