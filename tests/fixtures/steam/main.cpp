// Local test double. No Steam SDK, network, shell or real account.
#include <filesystem>
#include <fstream>
#include <iostream>
#include <string>

namespace fs = std::filesystem;
int main(int argc, char **argv) {
    if (argc != 10 || std::string(argv[5]) != "+login" ||
        std::string(argv[6]) != "offline_builder" ||
        std::string(argv[7]) != "+run_app_build" ||
        std::string(argv[9]) != "+quit") return 2;
    fs::path script(argv[8]);
    std::ifstream in(script);
    std::string text((std::istreambuf_iterator<char>(in)), {});
    for (auto directive : {"\"AppID\" \"432\"", "\"433\"", "\"SetLive\" \"qa\"",
                           "\"ContentRoot\" \"content\"", "\"recursive\" \"1\""})
        if (text.find(directive) == std::string::npos) return 3;
    if (text.find("Preview") != std::string::npos) return 4;
    fs::path content = script.parent_path() / "content";
    if (!fs::exists(content / "version.txt")) return 5;
    std::ofstream("calls.txt", std::ios::app) << "upload\n";
    std::cout << "private provider output offline_builder\n";
    if (fs::exists("disconnect")) return 6;
    fs::copy(content, "installed", fs::copy_options::recursive);
    std::cout << "Success! Successfully finished AppID 432 build (BuildID 872).\n";
}
