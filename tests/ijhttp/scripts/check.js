client.test("checked by a handler file", function () {
    client.assert(response.body.path.indexOf("stamp=s-ada") > 0, "path " + response.body.path);
});
